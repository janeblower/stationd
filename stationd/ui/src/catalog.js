export const DEFAULT_HA_DOMAINS = ["light", "switch", "cover", "climate", "media_player", "fan", "scene", "script"];

// `on(config)` says whether stationd is connected to it.
export const INTEGRATIONS = {
  home_assistant: {
    title: "Home Assistant",
    about: "Умный дом: устройства, датчики, сцены и скрипты из вашего Home Assistant.",
    on: (c) => !!c.skills?.home_assistant,
  },
  weather: {
    title: "Open-Meteo",
    about: "Прогноз погоды без ключа. Здесь задаётся домашнее место.",
    on: (c) => !!c.skills?.weather,
  },
  news: {
    title: "RSS",
    about: "Ленты новостей, из которых модель пересказывает заголовки.",
    on: (c) => !!c.skills?.news,
  },
  radio: {
    title: "Радиостанции",
    about: "Список интернет-радиостанций для плеера колонки.",
    on: (c) => !!c.skills?.radio,
  },
  speaker: {
    title: "Колонка",
    about: "Сама колонка: stationd отправляет директивы в aliced — ставит таймеры, меняет громкость, включает плеер.",
    on: () => true,
  },
};

// `domains`: a Home Assistant skill, switched by `skills.home_assistant.domains`.
// `name`: switched by `skills.disabled`.
export const SKILLS = [
  {
    id: "light",
    title: "Свет",
    integration: "home_assistant",
    domains: ["light"],
    about: "Включает и выключает свет, меняет яркость и цвет.",
    examples: ["Включи свет в коридоре", "Поставь всем светильникам красный", "Сделай свет на кухне на 30 процентов"],
    tools: ["ha_find", "ha_state", "ha_call"],
  },
  {
    id: "switch",
    title: "Розетки и выключатели",
    integration: "home_assistant",
    domains: ["switch"],
    about: "Включает и выключает умные розетки и реле.",
    examples: ["Включи чайник", "Выключи розетку в спальне"],
    tools: ["ha_find", "ha_state", "ha_call"],
  },
  {
    id: "scene",
    title: "Сцены и скрипты",
    integration: "home_assistant",
    domains: ["scene", "script"],
    about: "Запускает сцены и скрипты Home Assistant как готовые пресеты.",
    examples: ["Включи сцену кино", "Запусти скрипт «ухожу»"],
    tools: ["ha_find", "ha_state", "ha_call"],
  },
  {
    id: "weather",
    name: "weather",
    title: "Погода",
    integration: "weather",
    about: "Текущая погода и прогноз до 7 дней, дома или в названном городе.",
    examples: ["Какая погода?", "Погода в Москве на выходные"],
    tools: ["get_weather"],
  },
  {
    id: "timers",
    name: "timers",
    title: "Таймеры",
    integration: "speaker",
    about: "Ставит штатный таймер колонки до 24 часов; звенит сам, даже после перезапуска stationd.",
    examples: ["Поставь таймер на 5 минут", "Какие у меня таймеры?", "Отмени таймер"],
    tools: ["set_timer", "list_timers", "cancel_timer"],
  },
  {
    id: "reminders",
    name: "reminders",
    title: "Напоминания",
    integration: "speaker",
    about: "В назначенное время колонка говорит «Напоминаю: …».",
    examples: ["Напомни через 2 минуты проверить чайник", "Напомни завтра в 9 позвонить маме"],
    tools: ["set_reminder", "list_timers", "cancel_timer"],
  },
  {
    id: "news",
    name: "news",
    title: "Новости",
    integration: "news",
    about: "Пересказывает свежие заголовки из лент RSS.",
    examples: ["Что нового?", "Расскажи новости"],
    tools: ["get_news"],
  },
  {
    id: "radio",
    name: "radio",
    title: "Радио",
    integration: "radio",
    also: "speaker",
    about: "Включает интернет-радио на плеере колонки по названию станции.",
    examples: ["Включи радио Максимум", "Включи радио", "Выключи радио"],
    tools: ["play_radio", "stop_radio"],
  },
  {
    id: "volume",
    name: "volume",
    title: "Громкость",
    integration: "speaker",
    about: "Ставит уровень громкости, выключает и включает звук, называет текущую громкость.",
    examples: ["Громкость 5", "Выключи звук", "Какая громкость?"],
    tools: ["set_volume", "mute_sound", "get_volume"],
  },
];

// Handled by the speaker's own grammars; stationd never sees these.
export const LOCAL_ABILITIES = [
  ["Громче и тише", "«Громче», «Тише на 3»"],
  ["Пауза и стоп", "«Стоп», «Пауза», «Хватит» — останавливают и радио, и звонок таймера"],
  ["Bluetooth", "«Включи блютуз»"],
  ["Слово активации", "«Алиса»"],
];

export const skillsOfTool = (tool) => SKILLS.filter((s) => s.tools.includes(tool));

/** Whether skill `s` is on in config `c`: its integration is connected and the skill is not switched off. */
export function skillOn(s, c) {
  if (!INTEGRATIONS[s.integration].on(c)) return false;
  if (s.domains) {
    const domains = c.skills.home_assistant.domains ?? DEFAULT_HA_DOMAINS;
    return s.domains.every((d) => domains.includes(d));
  }
  return !(c.skills?.disabled ?? []).includes(s.name);
}
