# Навыки

Навык — умение колонки с выключателем, фразами и поведением без сети.
Общая схема «навык → инструменты → подключения» — в
[../concepts.md](../concepts.md).

| Навык | Подключение | Инструменты |
|---|---|---|
| [Свет](light.md) | Home Assistant | `ha_find`, `ha_state`, `ha_call` |
| [Розетки и выключатели](switches.md) | Home Assistant | `ha_find`, `ha_state`, `ha_call` |
| [Сцены и скрипты](scenes.md) | Home Assistant | `ha_find`, `ha_state`, `ha_call` |
| Другие устройства (`cover`, `climate`, `media_player`, `fan`) | Home Assistant | `ha_find`, `ha_state`, `ha_call` |
| [Погода](weather.md) | Open-Meteo | `get_weather` |
| [Таймеры](timers.md) | Колонка | `set_timer`, `list_timers`, `cancel_timer` |
| [Напоминания](reminders.md) | Колонка | `set_reminder`, `list_timers`, `cancel_timer` |
| [Новости](news.md) | RSS | `get_news` |
| [Радио](radio.md) | Радиостанции, Колонка | `play_radio`, `stop_radio` |
| [Громкость](volume.md) | Колонка | `set_volume`, `mute_sound`, `get_volume` |

Фразы в описаниях — примеры. Их разбирает LLM, поэтому формулировка может
быть любой.

Без интернета не работает ни один из этих навыков: распознавание (если
фраза не взята у офлайн-распознавателя), LLM и синтез — облачные. Без сети
колонка выполняет только свои умения: громче/тише, пауза/стоп, Bluetooth,
слово активации; уже поставленные таймеры звенят.

Кроме навыков модель отвечает на вопросы, ведёт беседу, называет время и
дату (они есть в системном промпте, пояс — `timezone`), переводит и
считает своими силами.
