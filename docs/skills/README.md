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
| [Списки](lists.md) | Home Assistant | `todo_list`, `todo_add`, `todo_remove` |
| [Найди телефон](phone.md) | Home Assistant | `find_phone` |
| [Таймеры](timers.md) | Колонка | `set_timer`, `list_timers`, `cancel_timer`, `pause_timer`, `resume_timer` |
| [Будильники](alarms.md) | Колонка | `set_alarm`, `list_timers`, `cancel_timer` |
| [Напоминания](reminders.md) | Колонка | `set_reminder`, `list_timers`, `cancel_timer` |
| [Новости](news.md) | RSS | `get_news` |
| [Радио](radio.md) | Радиостанции, Колонка | `play_radio`, `stop_radio` |
| [Музыка](music.md) | yt-resolver, Колонка | `play_music`, `pause_music`, `resume_music`, `stop_music`, `now_playing` |
| [Поиск в интернете](search.md) | Tavily | `web_search` |
| [Громкость](volume.md) | Колонка | `set_volume`, `mute_sound`, `get_volume` |
| [Звуки для сна](sounds.md) | Колонка | `play_sound`, `stop_sound`, `list_timers`, `cancel_timer` |
| [Ночной режим](night.md) | Колонка | нет; выключен по умолчанию |
| [Шёпот](../user-voice.md#шёпот) | Колонка | `whisper_mode` |

Фразы в описаниях — примеры. Их разбирает LLM, поэтому формулировка может
быть любой.

Без интернета не работает ни один из этих навыков: распознавание (если
фраза не взята у офлайн-распознавателя), LLM и синтез — облачные. Без сети
колонка выполняет только свои умения: громче/тише, пауза/стоп, Bluetooth,
слово активации; уже поставленные таймеры и будильники звенят, играющий
звук для сна продолжает играть, ночной режим держит потолок громкости.

Кроме навыков модель отвечает на вопросы, ведёт беседу, называет время и
дату (они есть в системном промпте, пояс — `timezone`), переводит и
считает своими силами.
