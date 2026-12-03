import { For, Show } from "solid-js";
import { DEFAULT_HA_DOMAINS, INTEGRATIONS, SKILLS } from "./catalog.js";
import { Row } from "./settings.jsx";
import { cfg, getPath } from "./state.js";

// Rows use the settings catalog format; `when` hides a row until its section is on.
const ROWS = {
  home_assistant: [
    {
      path: "skills.home_assistant",
      kind: "section",
      label: "Подключение",
      help: "Без него навыки умного дома не работают.",
      fresh: () => ({
        base_url: "http://homeassistant.local:8123",
        token_file: "keys/home_assistant",
        domains: [...DEFAULT_HA_DOMAINS],
      }),
    },
    { path: "skills.home_assistant.base_url", when: "skills.home_assistant", label: "Адрес Home Assistant", placeholder: "http://homeassistant.local:8123" },
    {
      path: "skills.home_assistant.token_file",
      when: "skills.home_assistant",
      label: "Файл токена",
      help: "Файл на колонке с долгоживущим токеном доступа. Токен сюда не передаётся; файл читается при каждом обращении.",
    },
    { path: "skills.home_assistant.cache_s", when: "skills.home_assistant", kind: "num", label: "Кэш списка устройств, с", placeholder: "30", help: "Как долго stationd не запрашивает список устройств заново." },
    {
      path: "skills.home_assistant.domains",
      when: "skills.home_assistant",
      kind: "lines",
      label: "Разрешённые домены",
      placeholder: DEFAULT_HA_DOMAINS.join("\n"),
      help: "Свет, розетки, сцены и скрипты включаются на странице «Навыки»; здесь — остальные домены (cover, climate, media_player, fan). Системные домены запрещены всегда.",
    },
  ],
  weather: [
    {
      path: "skills.weather",
      kind: "section",
      label: "Подключение",
      help: "Open-Meteo не требует ключа.",
      fresh: () => ({ name: "Москва", latitude: 55.7558, longitude: 37.6173 }),
    },
    { path: "skills.weather.name", when: "skills.weather", label: "Домашнее место", help: "Для вопросов, в которых не назван город." },
    { path: "skills.weather.latitude", when: "skills.weather", kind: "num", label: "Широта", help: "От −90 до 90." },
    { path: "skills.weather.longitude", when: "skills.weather", kind: "num", label: "Долгота", help: "От −180 до 180." },
  ],
  news: [
    { path: "skills.news", kind: "section", label: "Подключение", fresh: () => ({}) },
    {
      path: "skills.news.feeds",
      when: "skills.news",
      kind: "lines",
      label: "Ленты",
      placeholder: "https://rssexport.rbc.ru/rbcnews/news/30/full.rss\nhttps://tass.ru/rss/v2.xml\nhttps://ria.ru/export/rss2/archive/index.xml",
      help: "Адреса RSS по одному на строку; пусто — РБК, ТАСС и РИА.",
    },
  ],
  radio: [
    { path: "skills.radio", kind: "section", label: "Подключение", fresh: () => ({}) },
    {
      path: "skills.radio.stations",
      when: "skills.radio",
      kind: "pairs",
      label: "Станции",
      placeholder: "Радио Рекорд = https://hls-01-radiorecord.hostingradio.ru/record/112/playlist.m3u8",
      help: "«Название = адрес» по одному на строку; пусто — набор по умолчанию. Плеер колонки играет HLS (.m3u8), Icecast-потоки не играют.",
    },
    { path: "skills.radio.default", when: "skills.radio", label: "Станция по умолчанию", placeholder: "Радио Рекорд", help: "Для «включи радио» без названия; должна быть в списке." },
  ],
  speaker: [{ path: "listen", readOnly: true, label: "Адрес для aliced", help: "Сюда подключается голосовой клиент колонки; через это соединение stationd отправляет ей директивы." }],
};

export function Integrations() {
  return (
    <section>
      <p class="hint">
        К чему подключается stationd. Что колонка с этим делает, включается на странице <a href="#skills">Навыки</a>.
      </p>
      <For each={Object.keys(INTEGRATIONS)}>{(id) => <Integration id={id} />}</For>
    </section>
  );
}

function Integration(props) {
  const it = INTEGRATIONS[props.id];
  const skills = SKILLS.filter((s) => s.integration === props.id || s.also === props.id);
  const rows = () => ROWS[props.id].filter((s) => !s.when || getPath(cfg, s.when));
  return (
    <details class="group" open>
      <summary>
        {it.title}
        <span class={["badge", { warn: !it.on(cfg) }]}>{it.on(cfg) ? "подключено" : "не подключено"}</span>
      </summary>
      <p class="hint pad">
        {it.about}{" "}
        <Show when={skills.length}>
          Навыки: <a href="#skills">{skills.map((s) => s.title).join(", ")}</a>.
        </Show>
      </p>
      <For each={rows()}>{(s) => <Row s={s} />}</For>
    </details>
  );
}
