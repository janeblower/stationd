import { For, Show } from "solid-js";
import { CONNECTION_STATES, all, connectionState, health, skillsUsing, toolsUsing } from "./model.js";
import { HttpConnectionEditor } from "./plugedit.jsx";
import { Row } from "./settings.jsx";
import { cfg, getPath } from "./state.js";

const at = (plugin, id) => `plugins.${plugin}.connections.${id}`;
const HA = at("home_assistant", "home_assistant");
const WEATHER = at("weather", "open_meteo");
const RSS = at("news", "rss");
const RADIO = at("radio", "radio");

// Rows use the settings catalog format; `when` hides a row until its section is on.
const ROWS = {
  home_assistant: [
    {
      path: HA,
      kind: "section",
      label: "Подключение",
      help: "Без него навыки умного дома не работают.",
      fresh: () => ({ type: "home_assistant", base_url: "http://homeassistant.local:8123", token_file: "keys/home_assistant" }),
    },
    { path: `${HA}.base_url`, when: HA, label: "Адрес Home Assistant", placeholder: "http://homeassistant.local:8123" },
    {
      path: `${HA}.token_file`,
      when: HA,
      label: "Файл токена",
      help: "Файл на колонке с долгоживущим токеном доступа. Токен сюда не передаётся; файл читается при каждом обращении.",
    },
    { path: `${HA}.cache_s`, when: HA, kind: "num", label: "Кэш списка устройств, с", placeholder: "30", help: "Как долго stationd не запрашивает список устройств заново." },
  ],
  open_meteo: [
    {
      path: WEATHER,
      kind: "section",
      label: "Подключение",
      help: "Open-Meteo не требует ключа.",
      fresh: () => ({ type: "open_meteo", name: "Москва", latitude: 55.7558, longitude: 37.6173 }),
    },
    { path: `${WEATHER}.name`, when: WEATHER, label: "Домашнее место", help: "Для вопросов, в которых не назван город." },
    { path: `${WEATHER}.latitude`, when: WEATHER, kind: "num", label: "Широта", help: "От −90 до 90." },
    { path: `${WEATHER}.longitude`, when: WEATHER, kind: "num", label: "Долгота", help: "От −180 до 180." },
  ],
  rss: [
    { path: RSS, kind: "section", label: "Подключение", fresh: () => ({ type: "rss" }) },
    {
      path: `${RSS}.feeds`,
      when: RSS,
      kind: "lines",
      label: "Ленты",
      placeholder: "https://rssexport.rbc.ru/rbcnews/news/30/full.rss\nhttps://tass.ru/rss/v2.xml\nhttps://ria.ru/export/rss2/archive/index.xml",
      help: "Адреса RSS по одному на строку; пусто — РБК, ТАСС и РИА.",
    },
  ],
  radio: [
    { path: RADIO, kind: "section", label: "Подключение", fresh: () => ({ type: "radio" }) },
    {
      path: `${RADIO}.stations`,
      when: RADIO,
      kind: "pairs",
      label: "Станции",
      placeholder: "Радио Рекорд = https://hls-01-radiorecord.hostingradio.ru/record/112/playlist.m3u8",
      help: "«Название = адрес» по одному на строку; пусто — набор по умолчанию. Плеер колонки играет HLS (.m3u8), Icecast-потоки не играют.",
    },
    { path: `${RADIO}.default`, when: RADIO, label: "Станция по умолчанию", placeholder: "Радио Рекорд", help: "Для «включи радио» без названия; должна быть в списке." },
  ],
  device: [{ path: "listen", readOnly: true, label: "Адрес для aliced", help: "Сюда подключается голосовой клиент колонки; через это соединение stationd отправляет ей директивы." }],
};

export function Connections(props) {
  // Ids, not objects: the objects are rebuilt on every edit, which would remount the editors.
  const ids = () => all(cfg, "connections").map((c) => c.id);
  return (
    <section>
      <div class="bar">
        <p class="hint grow">
          К чему подключается stationd. Состояние проверяет запущенный stationd раз в минуту; новое подключение
          проверяется после сохранения. Если подключение недоступно, его инструменты не предлагаются модели, а
          навыки помечаются на странице <a href="#skills">Навыки</a>.
        </p>
        <button onClick={props.refresh}>Обновить</button>
      </div>
      <For each={ids()}>{(id) => <Connection id={id} guard={props.guard} />}</For>
    </section>
  );
}

export function StateBadge(props) {
  return (
    <span
      class={["badge", { ok: props.state === "up", bad: props.state === "down", warn: props.state === "off" }]}
      title={props.error ?? ""}
    >
      {CONNECTION_STATES[props.state]}
    </span>
  );
}

function Connection(props) {
  const c = () => all(cfg, "connections").find((x) => x.id === props.id) ?? {};
  const rows = () => (ROWS[props.id] ?? []).filter((s) => !s.when || getPath(cfg, s.when));
  const state = () => connectionState(cfg, props.id);
  const tools = () => toolsUsing(cfg, props.id);
  const skills = () => [...new Set(tools().flatMap((t) => skillsUsing(cfg, t.name).map((s) => s.title)))];
  return (
    <details class="group" open>
      <summary>
        {c().title}
        <StateBadge state={state()} error={health()[props.id]?.error} />
      </summary>
      <Show when={c().description}>
        <p class="hint pad">{c().description}</p>
      </Show>
      <Show when={state() === "down"}>
        <p class="bad pad">Ошибка проверки: {health()[props.id]?.error}</p>
      </Show>
      <p class="hint pad">
        Инструменты:{" "}
        <a href="#tools">
          <For each={tools()}>
            {(t, i) => (
              <>
                {i() ? ", " : ""}
                <code>{t.name}</code>
              </>
            )}
          </For>
        </a>
        <Show when={skills().length}>
          {" "}· Навыки: <a href="#skills">{skills().join(", ")}</a>
        </Show>
      </p>
      <For each={rows()}>{(s) => <Row s={s} />}</For>
      <Show when={["http", "mcp"].includes(c().type) && c().plugin}>
        <HttpConnectionEditor plugin={c().plugin} id={props.id} guard={props.guard} />
      </Show>
    </details>
  );
}
