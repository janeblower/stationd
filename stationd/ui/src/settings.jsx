import { createSignal, For, Match, Show, Switch } from "solid-js";
import { Area, Check, Lines, Num, Pairs, Text } from "./fields.jsx";
import { cfg, changes, edit, getPath, savedValue, setPath } from "./state.js";

// Settings that are not part of a fallback chain. `when` hides a row until its
// section is on; `readOnly` rows could cut this panel off if edited from it.
const GROUPS = [
  [
    "Ответы ассистента",
    [
      { path: "assistant.system_prompt", kind: "area", rows: 8, label: "Системный промпт", help: "Инструкция, которую модель получает перед каждым разговором." },
      { path: "assistant.error_phrase", label: "Фраза при ошибке", help: "Звучит, если ни одна модель не смогла ответить." },
      { path: "assistant.no_balance_phrase", label: "Фраза, когда кончились деньги", help: "Звучит, если запрос не прошёл из-за нулевого баланса провайдера." },
      { path: "assistant.phrases_dir", label: "Папка готовых фраз", placeholder: "phrases", help: "Озвученные служебные фразы хранятся здесь и звучат без сети." },
    ],
  ],
  [
    "Контекст диалога",
    [
      { path: "assistant.history_turns", kind: "num", label: "Помнить реплик", placeholder: "6", help: "Сколько последних реплик разговора модель видит вместе с вопросом." },
      { path: "assistant.history_ttl_s", kind: "num", label: "Забывать через, с", placeholder: "300", help: "После паузы такой длины разговор начинается заново." },
    ],
  ],
  [
    "Навыки",
    [
      {
        path: "skills.weather",
        kind: "section",
        label: "Погода (Open-Meteo)",
        help: "Модель сможет узнавать текущую погоду и прогноз.",
        fresh: () => ({ name: "Москва", latitude: 55.7558, longitude: 37.6173 }),
      },
      { path: "skills.weather.name", when: "skills.weather", label: "Место по умолчанию", help: "Для вопросов, в которых не назван город." },
      { path: "skills.weather.latitude", when: "skills.weather", kind: "num", label: "Широта", help: "От −90 до 90." },
      { path: "skills.weather.longitude", when: "skills.weather", kind: "num", label: "Долгота", help: "От −180 до 180." },
      {
        path: "skills.home_assistant",
        kind: "section",
        label: "Home Assistant",
        help: "Модель сможет узнавать состояние устройств и управлять ими.",
        fresh: () => ({ base_url: "http://homeassistant.local:8123", token_file: "keys/home_assistant" }),
      },
      { path: "skills.home_assistant.base_url", when: "skills.home_assistant", label: "Адрес Home Assistant", placeholder: "http://homeassistant.local:8123" },
      {
        path: "skills.home_assistant.token_file",
        when: "skills.home_assistant",
        label: "Файл токена",
        help: "Файл на колонке с долгоживущим токеном доступа. Токен сюда не передаётся; файл читается при каждом обращении.",
      },
      {
        path: "skills.home_assistant.domains",
        when: "skills.home_assistant",
        kind: "lines",
        label: "Разрешённые домены",
        placeholder: "light\nswitch\ncover\nclimate\nmedia_player\nfan\nscene\nscript",
        help: "По одному на строку; пусто — набор по умолчанию. Системные домены (homeassistant, shell_command и подобные) запрещены всегда.",
      },
      { path: "skills.home_assistant.cache_s", when: "skills.home_assistant", kind: "num", label: "Список устройств обновлять раз в, с", placeholder: "30" },
      {
        path: "skills.news",
        kind: "section",
        label: "Новости (RSS)",
        help: "Модель сможет пересказывать свежие заголовки.",
        fresh: () => ({}),
      },
      {
        path: "skills.news.feeds",
        when: "skills.news",
        kind: "lines",
        label: "Ленты",
        placeholder: "https://rssexport.rbc.ru/rbcnews/news/30/full.rss\nhttps://tass.ru/rss/v2.xml\nhttps://ria.ru/export/rss2/archive/index.xml",
        help: "Адреса RSS по одному на строку; пусто — РБК, ТАСС и РИА.",
      },
      {
        path: "skills.radio",
        kind: "section",
        label: "Радио",
        help: "Модель сможет включать интернет-радио по названию станции.",
        fresh: () => ({}),
      },
      {
        path: "skills.radio.stations",
        when: "skills.radio",
        kind: "pairs",
        label: "Станции",
        placeholder: "Радио Рекорд = https://hls-01-radiorecord.hostingradio.ru/record/112/playlist.m3u8",
        help: "«Название = адрес» по одному на строку; пусто — набор по умолчанию. Плеер колонки играет HLS (.m3u8), Icecast-потоки не играют.",
      },
      { path: "skills.radio.default", when: "skills.radio", label: "Станция по умолчанию", placeholder: "Радио Рекорд", help: "Для «включи радио» без названия; должна быть в списке." },
      { path: "skills.timeout_ms", when: "skills", kind: "num", label: "Таймаут навыка, мс", placeholder: "3000", help: "Медленный навык вернёт модели ошибку вместо ответа." },
    ],
  ],
  [
    "Система и доступ",
    [
      { path: "timezone", label: "Часовой пояс", placeholder: "Europe/Moscow", help: "Зона IANA для времени, которое называет ассистент; часы колонки идут в UTC." },
      { path: "listen", readOnly: true, label: "Адрес для aliced", help: "Сюда подключается голосовой клиент колонки." },
      { path: "ui.listen", when: "ui", readOnly: true, label: "Адрес панели" },
      { path: "ui.password_file", when: "ui", readOnly: true, label: "Файл пароля панели" },
    ],
  ],
];

const OPEN_BY_DEFAULT = 2;
const shown = (v) => (v === undefined ? "не задано" : typeof v === "string" ? v : JSON.stringify(v));

export function Settings() {
  const [query, setQuery] = createSignal("");
  const matches = (s) => {
    const q = query().trim().toLocaleLowerCase("ru-RU");
    return !q || [s.path, s.label, s.help ?? ""].join(" ").toLocaleLowerCase("ru-RU").includes(q);
  };
  const visible = (rows) => rows.filter((s) => (!s.when || getPath(cfg, s.when)) && matches(s));
  const total = () => GROUPS.reduce((n, [, rows]) => n + visible(rows).length, 0);

  return (
    <section>
      <div class="bar">
        <input
          type="search"
          class="grow"
          placeholder="Найти настройку или её описание"
          value={query()}
          onInput={(e) => setQuery(e.currentTarget.value)}
        />
      </div>
      <p class="hint">
        {query() ? `Найдено настроек: ${total()}` : "Ключи и токены здесь не показываются."} Каждое сохранение
        перезапускает stationd.
      </p>
      <For each={GROUPS}>
        {([title, rows], i) => (
          <Show when={visible(rows).length}>
            <details class="group" open={!!query() || i() < OPEN_BY_DEFAULT}>
              <summary>
                {title}
                <span class="count">{visible(rows).length}</span>
              </summary>
              <For each={visible(rows)}>{(s) => <Row s={s} />}</For>
            </details>
          </Show>
        )}
      </For>
    </section>
  );
}

function Row(props) {
  const s = props.s;
  const value = () => getPath(cfg, s.path);
  const set = (v) => edit((c) => setPath(c, s.path, v));
  const changed = () => changes().some((p) => p === s.path || p.startsWith(`${s.path}.`));
  const toggle = (on) =>
    edit((c) => {
      if (on) return setPath(c, s.path, s.fresh());
      setPath(c, s.path, undefined);
    });
  return (
    <div class={["row", { changed: changed() }]}>
      <div class="about">
        <b>{s.label}</b>
        <Show when={s.help}>
          <span class="hint">{s.help}</span>
        </Show>
        <code>{s.path}</code>
        <Show when={s.readOnly}>
          <span class="badge">только в файле на колонке</span>
        </Show>
        <Show when={changed() && s.kind !== "section"}>
          <span class="badge warn">изменено, сейчас: {shown(savedValue(s.path))}</span>
        </Show>
      </div>
      <div class="editor">
        <Switch fallback={<Text class="bare" label={s.label} value={value()} placeholder={s.placeholder} readOnly={s.readOnly} onValue={set} />}>
          <Match when={s.kind === "section"}>
            <Check label={value() ? "Включено" : "Выключено"} value={!!value()} onValue={toggle} />
          </Match>
          <Match when={s.kind === "num"}>
            <Num class="bare" label={s.label} value={value()} placeholder={s.placeholder} onValue={set} />
          </Match>
          <Match when={s.kind === "area"}>
            <Area class="bare" label={s.label} rows={s.rows} value={value()} placeholder={s.placeholder} onValue={set} />
          </Match>
          <Match when={s.kind === "pairs"}>
            <Pairs class="bare" label={s.label} rows={8} value={value()} placeholder={s.placeholder} onValue={set} />
          </Match>
          <Match when={s.kind === "lines"}>
            <Lines class="bare" label={s.label} rows={8} value={value()} placeholder={s.placeholder} onValue={set} />
          </Match>
        </Switch>
      </div>
    </div>
  );
}
