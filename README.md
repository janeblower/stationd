# stationd

[![CI](https://github.com/janeblower/stationd/actions/workflows/ci.yml/badge.svg)](https://github.com/janeblower/stationd/actions/workflows/ci.yml)

Голосовой ассистент для Яндекс Станции Миди с root-доступом, который
работает без сервисов Яндекса.

Штатный голосовой клиент колонки `aliced` по-прежнему слушает слово
«Алиса», но отвечает ему не облако Яндекса, а `stationd` — демон на Rust,
который работает на самой колонке и занимает место сервера Uniproxy на
`127.0.0.1:8443`. Распознавание речи, ответ и синтез `stationd` берёт у
провайдеров с OpenAI-совместимым API (например, OpenRouter) или у
офлайн-распознавателя колонки. Доступ колонки к Яндексу закрыт сетевой
блокировкой.

## Статус

Рабочий прототип для одной колонки. Проверено на Яндекс Станции Миди с
root и SSH. Другие модели не проверялись. Что проверено голосом, а что
только по журналу, указано в описании каждого навыка.

## Что умеет

- Ответы на вопросы и беседа через LLM с короткой памятью разговора.
- Каскад «распознавание → LLM → синтез» с запасными маршрутами и потоковой
  озвучкой по предложениям; первый звук примерно через 1–2,3 с после конца
  фразы.
- Офлайн-распознавание колонки для уверенных фраз, облачное — для
  остальных.
- Навыки:
  - умный дом через Home Assistant: свет, розетки и выключатели, сцены и
    скрипты;
  - погода (Open-Meteo), новости (RSS), интернет-радио;
  - музыка с YouTube Music через свой сервис
    [yt-resolver](deploy/helm/yt-resolver/README.md): «включи Кино»,
    пауза, «что играет»;
  - списки покупок и дел (`todo` Home Assistant), «найди телефон»
    (критическое уведомление через приложение HA);
  - таймеры с паузой и будильники (звенит сама колонка), напоминания
    голосом;
  - звуки для сна: шум дождя, моря, белый, розовый, коричневый, свои
    ссылки, таймер сна;
  - громкость: уровень, выключение звука, текущая громкость; ночной режим
    с потолком громкости и тихим голосом.
- Веб-панель в локальной сети: подключения, инструменты, навыки, цепочки,
  провайдеры, настройки, журнал.
- Сетевая блокировка Яндекса: IP, DNS, порт локального управления.

Чего нет: Яндекс Музыки, музыкального будильника, звонков, поиска в интернете и прочего
— полный список в [docs/vs-yandex.md](docs/vs-yandex.md).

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
$SSH '/etc/init.d/S96stationd start; tail -n 20 /data/opt/stationd/stationd.log'
```

В журнале должно появиться `listening on 127.0.0.1:8443`, а через минуту
колонка начнёт отвечать.

## Документация

| Документ | О чём |
|---|---|
| [docs/architecture.md](docs/architecture.md) | Как устроено: aliced, stationd, провайдеры, каскад, директивы |
| [docs/concepts.md](docs/concepts.md) | Подключения, инструменты, навыки и пакеты |
| [docs/skills/](docs/skills/README.md) | Каждый навык: фразы, настройки, ограничения |
| [docs/router.md](docs/router.md) | Маршрутизатор: правила, модели выбора, маршруты |
| [docs/fillers.md](docs/fillers.md) | Фразы-заполнители: «Ищу.», «Секунду.» пока готовится ответ |
| [docs/user-voice.md](docs/user-voice.md) | Шёпот, ложные срабатывания, шум и темп по голосу пользователя; калибровка |
| [docs/tools.md](docs/tools.md) | Справочник инструментов модели |
| [docs/speech-engines.md](docs/speech-engines.md) | Свои движки речи: Wyoming, Home Assistant, Vosk, sherpa-onnx, HTTP |
| [docs/connections.md](docs/connections.md) | Подключение Home Assistant, Open-Meteo, RSS, радио, yt-resolver, Tavily, колонки |
| [docs/vs-yandex.md](docs/vs-yandex.md) | Сравнение с нативной Алисой |
| [docs/device.md](docs/device.md) | Что колонка распознаёт сама, блокировка Яндекса, резервные копии |
| [docs/setup.md](docs/setup.md) | Сборка, установка, справочник конфига, ключи, панель |
| [docs/operations.md](docs/operations.md) | Журнал, диагностика, обновление, откат |
| [docs/security.md](docs/security.md) | Модель угроз и правила безопасности |
| [docs/development.md](docs/development.md) | Структура репозитория, сборка, тесты, стиль коммитов |
| [stationd/deploy/README.md](stationd/deploy/README.md) | Загрузочные скрипты |
