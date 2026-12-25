# stationd

[![CI](https://github.com/janeblower/stationd/actions/workflows/ci.yml/badge.svg)](https://github.com/janeblower/stationd/actions/workflows/ci.yml)

Голосовой ассистент для Яндекс Станции Миди с root-доступом, который
работает без сервисов Яндекса.

Штатный голосовой клиент колонки `aliced` по-прежнему слушает слово
«Алиса», но отвечает ему не облако Яндекса, а `stationd` — демон на Rust,
который работает на самой колонке и занимает место сервера Uniproxy на
`127.0.0.1:8443`. Распознавание речи, ответ и синтез `stationd` берёт у
провайдеров с OpenAI-совместимым API (например, OpenRouter), у своих
движков речи или у офлайн-распознавателя колонки. Доступ колонки к Яндексу закрыт сетевой
блокировкой.

## Статус

Рабочий прототип для одной колонки. Проверено на Яндекс Станции Миди с
root и SSH. Другие модели не проверялись. Что проверено голосом, а что
только по журналу, указано в описании каждого навыка.

## Как идёт запрос

«Алиса» → `aliced` → `stationd` → STT (офлайн-распознаватель колонки или
облако) → маршрутизатор → LLM с инструментами → TTS → `aliced`.

## Что умеет

- Ответы на вопросы и беседа через LLM с короткой памятью разговора.
- Цепочки STT, LLM и TTS с запасными маршрутами и потоковой озвучкой по
  предложениям; первый звук примерно через 1–2,3 с после конца фразы.
- Речь у OpenAI-совместимых провайдеров или у своих движков: Wyoming,
  Home Assistant, Vosk и sherpa-onnx по WebSocket, любой HTTP API.
- Маршрутизатор: простые команды выполняются правилами без модели, модель
  получает только нужные инструменты.
- Фразы-заполнители («Ищу.», «Секунду.») вместо тишины, пока готовится
  долгий ответ.
- Голос пользователя: ответ шёпотом на шёпот, «говори шёпотом», отсев
  ложных срабатываний, короткие ответы в шуме, темп речи.
- Навыки ([список](docs/skills/README.md)):
  - умный дом через Home Assistant: свет, розетки, сцены и скрипты, шторы,
    климат и другие устройства;
  - списки покупок и дел, «найди телефон»;
  - погода (Open-Meteo), новости (RSS), интернет-радио;
  - поиск в интернете (Tavily, запасная модель с поиском);
  - музыка с YouTube Music через свой сервис
    [yt-resolver](deploy/helm/yt-resolver/README.md): «включи Кино», пауза,
    «продолжи», «что играет»;
  - таймеры с паузой, будильники (звенит сама колонка), напоминания;
  - звуки для сна, громкость, ночной режим.
- Свои пакеты: инструменты HTTP, MCP, скрипты Home Assistant и Rhai.
- Веб-панель по HTTPS в локальной сети.
- Сетевая блокировка Яндекса: IP, DNS, порт локального управления.

## Чего нет

Яндекс Музыки, музыкального будильника, звонков, продолжения разговора без
слова активации, распознавания членов семьи, мультирума. Без интернета
колонка выполняет только свои команды. Полный список —
[docs/vs-yandex.md](docs/vs-yandex.md).

## Быстрый старт

Нужны колонка с root и SSH, ключ провайдера и на компьютере
Rust, zig и `cargo-zigbuild`. Подробно — в [docs/setup.md](docs/setup.md).

```sh
cd stationd
cargo zigbuild --release --target aarch64-unknown-linux-musl --bin stationd

SSH="ssh -p 2222 -i ../station_ed25519 root@192.168.x.x"
$SSH 'mkdir -p /data/opt/stationd/bin /data/opt/stationd/keys && chmod 700 /data/opt/stationd/keys'
$SSH 'cat >/data/opt/stationd/bin/stationd && chmod 755 /data/opt/stationd/bin/stationd' \
  <target/aarch64-unknown-linux-musl/release/stationd
$SSH 'umask 077; cat >/data/opt/stationd/keys/openrouter' <путь/к/файлу-ключа
$SSH 'cat >/data/opt/stationd/config.json' <config.json   # см. docs/setup.md#конфиг

sh deploy/install.sh -p 2222 -i ../station_ed25519 root@192.168.x.x
$SSH '/etc/init.d/S96stationd start; tail -n 20 /tmp/stationd/stationd.log'
```

В журнале должно появиться `listening on 127.0.0.1:8443`, а через минуту
колонка начнёт отвечать.

## Документация

| Документ | О чём |
|---|---|
| [docs/architecture.md](docs/architecture.md) | Как устроено: aliced, stationd, путь запроса, цепочки, директивы |
| [docs/concepts.md](docs/concepts.md) | Подключения, инструменты, навыки и пакеты |
| [docs/skills/](docs/skills/README.md) | Каждый навык: фразы, настройки, работа без сети, ограничения |
| [docs/tools.md](docs/tools.md) | Справочник инструментов модели |
| [docs/router.md](docs/router.md) | Маршрутизатор: правила, модели выбора, маршруты |
| [docs/fillers.md](docs/fillers.md) | Фразы-заполнители |
| [docs/user-voice.md](docs/user-voice.md) | Шёпот, ложные срабатывания, шум и темп; калибровка |
| [docs/speech-engines.md](docs/speech-engines.md) | Свои движки речи: Wyoming, Home Assistant, Vosk, sherpa-onnx, HTTP |
| [docs/alice.md](docs/alice.md) | Алиса Яндекса как провайдер: слух, текст и голос через облако, одно исключение в файрволе |
| [docs/connections.md](docs/connections.md) | Home Assistant, Open-Meteo, RSS, радио, yt-resolver, Tavily, колонка, HTTP, MCP |
| [docs/plugins.md](docs/plugins.md) | Свои пакеты: формат, инструменты, безопасность |
| [docs/rhai-host.md](docs/rhai-host.md) | Функции хоста для скриптов Rhai |
| [docs/vs-yandex.md](docs/vs-yandex.md) | Сравнение с нативной Алисой |
| [docs/vs-yajarvis.md](docs/vs-yajarvis.md) | Сравнение с YaJarvis: архитектура, возможности, риски |
| [docs/yandex-libs.md](docs/yandex-libs.md) | Библиотеки прошивки: за что отвечали, чем заменены, что ещё нужно |
| [docs/device.md](docs/device.md) | Что колонка распознаёт сама, блокировка Яндекса, резервные копии |
| [docs/setup.md](docs/setup.md) | Сборка, установка, справочник конфига, ключи, панель |
| [docs/operations.md](docs/operations.md) | Журнал, диагностика, обновление |
| [docs/security.md](docs/security.md) | Модель угроз и правила безопасности |
| [docs/development.md](docs/development.md) | Структура репозитория, сборка, тесты, стиль |
| [stationd/deploy/README.md](stationd/deploy/README.md) | Загрузочные скрипты, пакет yse, удаление |
| [deploy/helm/yt-resolver/README.md](deploy/helm/yt-resolver/README.md) | Сервис yt-resolver для музыки |
| [docs/examples/plugins/](docs/examples/plugins/currency.json) | Примеры пакетов: курс валют, MCP Home Assistant, скрипт Rhai |

## Лицензия

GNU GPL версии 3, см. [LICENSE](LICENSE). Зависимость `smartstring`
(через rhai) распространяется под MPL-2.0, её исходники:
https://github.com/bodil/smartstring.
