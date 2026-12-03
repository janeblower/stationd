# Интеграции, навыки и инструменты

В документации и в веб-панели используются три понятия.

| Понятие | Что это | Где настраивается |
|---|---|---|
| **Интеграция** | Внешняя система, к которой подключается `stationd` | Панель → Интеграции, разделы `skills.*` конфига |
| **Навык** | Умение колонки для пользователя: фразы, выключатель, поведение без сети | Панель → Навыки, `skills.disabled` и `skills.home_assistant.domains` |
| **Инструмент** | Функция, которую может вызвать LLM | Не настраивается; набор зависит от навыков. Панель → Инструменты |

## Интеграции

| Интеграция | Что это | Раздел конфига | Подробно |
|---|---|---|---|
| Home Assistant | Ваш сервер умного дома, REST и WebSocket API | `skills.home_assistant` | [integrations.md](integrations.md#home-assistant) |
| Open-Meteo | Погода без ключа | `skills.weather` | [integrations.md](integrations.md#open-meteo) |
| RSS | Ленты новостей | `skills.news` | [integrations.md](integrations.md#rss) |
| Радиостанции | Список HLS-потоков | `skills.radio` | [integrations.md](integrations.md#радиостанции) |
| Колонка | Сама колонка: директивы `aliced` | `listen`, всегда подключена | [integrations.md](integrations.md#колонка) |

Интеграция включена, когда в конфиге есть её раздел. Home Assistant
вдобавок требует непустой файл токена.

## Навыки

Навык работает, когда подключена его интеграция и он не выключен.

| Навык | Интеграция | Как выключить | Инструменты |
|---|---|---|---|
| [Свет](skills/light.md) | Home Assistant | Убрать `light` из `skills.home_assistant.domains` | `ha_find`, `ha_state`, `ha_call` |
| [Розетки и выключатели](skills/switches.md) | Home Assistant | Убрать `switch` из `domains` | `ha_find`, `ha_state`, `ha_call` |
| [Сцены и скрипты](skills/scenes.md) | Home Assistant | Убрать `scene` и `script` из `domains` | `ha_find`, `ha_state`, `ha_call` |
| [Погода](skills/weather.md) | Open-Meteo | `weather` в `skills.disabled` | `get_weather` |
| [Таймеры](skills/timers.md) | Колонка | `timers` в `skills.disabled` | `set_timer`, `list_timers`, `cancel_timer` |
| [Напоминания](skills/reminders.md) | Колонка | `reminders` в `skills.disabled` | `set_reminder`, `list_timers`, `cancel_timer` |
| [Новости](skills/news.md) | RSS | `news` в `skills.disabled` | `get_news` |
| [Радио](skills/radio.md) | Радиостанции, Колонка | `radio` в `skills.disabled` | `play_radio`, `stop_radio` |
| [Громкость](skills/volume.md) | Колонка | `volume` в `skills.disabled` | `set_volume`, `mute_sound`, `get_volume` |

Все навыки из таблицы работают через `stationd` и облачные LLM и синтез,
поэтому без интернета не работают. Исключение — звонок уже поставленного
таймера: его ведёт сама колонка.

Особенности:

- `list_timers` и `cancel_timer` предлагаются, пока включены таймеры
  **или** напоминания.
- Инструменты `ha_*` предлагаются, пока подключён Home Assistant, даже
  если все три навыка умного дома выключены. Тогда `ha_call` может
  управлять только остальными разрешёнными доменами (`cover`, `climate`,
  `media_player`, `fan`), если они есть в `domains`. Отдельных навыков у
  этих доменов нет; они не проверялись.
- Выключенный навык убирает свои инструменты из запроса к модели, а
  вызов такого инструмента отклоняется (`no such tool`).

### Умения самой колонки

Эти команды колонка выполняет сама, `stationd` их не видит. Выключить их
из `stationd` нельзя, в панели они показаны только для справки.

| Умение | Примеры |
|---|---|
| Громче и тише | «Громче», «Тише на 3» |
| Пауза и стоп | «Стоп», «Пауза», «Хватит» — останавливают и радио, и звонок таймера |
| Bluetooth | «Включи блютуз» |
| Слово активации | «Алиса», «Яндекс», «Ясмина» |

Как колонка их распознаёт — в [device.md](device.md#что-колонка-распознаёт-сама).

## Инструменты

Инструмент — функция в формате OpenAI tool calling: имя, описание и
JSON-схема параметров. Модель решает сама, когда его вызвать. Ошибка
инструмента возвращается модели как `{"error": "…"}`, и она отвечает
пользователю словами.

Полный справочник — [tools.md](tools.md). Список, который модель видит
сейчас, отдаёт `GET /api/tools` и показывает страница панели
«Инструменты».
