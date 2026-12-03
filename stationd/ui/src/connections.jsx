import { createSignal, createStore, For, Show, snapshot } from "solid-js";
import { api } from "./api.js";
import { Actions, PluginChoice, createPluginChoice, focusFirst } from "./create.jsx";
import { Modal, TitleId, checkPlugin, createNamed, idProblem, merged, say, useAction } from "./dialog.jsx";
import { Lines, Num, Pairs, Text } from "./fields.jsx";
import { CONNECTION_STATES, all, connectionState, health, setMcpList, skillsUsing, toolsUsing } from "./model.js";
import { HttpConnectionEditor, HttpConnectionFields, storeBind } from "./plugedit.jsx";
import { Row } from "./settings.jsx";
import { cfg, edit, getPath, put, setNewConnKeys, setPath } from "./state.js";

const at = (plugin, id) => `plugins.${plugin}.connections.${id}`;
const HA = at("home_assistant", "home_assistant");
const WEATHER = at("weather", "open_meteo");
const RSS = at("news", "rss");
const RADIO = at("radio", "radio");
const YT = at("music", "yt_resolver");
const TAVILY = at("search", "tavily");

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
  yt_resolver: [
    {
      path: YT,
      kind: "section",
      label: "Подключение",
      help: "Адрес вашего yt-resolver и его токен (ключ). Сервис в домашней сети, поэтому частные адреса разрешены.",
      fresh: () => ({
        type: "http",
        base_url: "https://yt.example.com",
        auth: { header: "Authorization", scheme: "Bearer" },
        health_path: "/healthz",
        allow_private: true,
      }),
    },
  ],
  tavily: [
    {
      path: TAVILY,
      kind: "section",
      label: "Подключение",
      help: "Поисковый API Tavily. Ключ задаётся после добавления; проверка связи — запрос к /usage, он кредитов не тратит.",
      fresh: () => ({
        type: "http",
        base_url: "https://api.tavily.com",
        auth: { header: "Authorization", scheme: "Bearer" },
        health_path: "/usage",
      }),
    },
  ],
  device: [{ path: "listen", readOnly: true, label: "Адрес для aliced", help: "Сюда подключается голосовой клиент колонки; через это соединение stationd отправляет ей директивы." }],
};

// The commonest health errors, said in the panel's language; the rest stay as stationd wrote them.
const HEALTH_ERRORS = [
  [/secret is not set/, "не задан секрет — введите его в поле «Новый секрет»"],
  [/is in a private network/, "адрес в домашней сети, а подключению это не разрешено"],
];
const healthError = (e) => HEALTH_ERRORS.find(([re]) => re.test(e ?? ""))?.[1] ?? e;

/** The settings a built-in http connection starts from, or undefined. */
export const builtinConnectionDefaults = (id) => ROWS[id]?.[0]?.fresh?.();

export function Connections(props) {
  // Ids, not objects: the objects are rebuilt on every edit, which would remount the editors.
  const ids = () => all(cfg, "connections").map((c) => c.id);
  const [adding, setAdding] = createSignal(false);
  return (
    <section>
      <div class="bar">
        <p class="hint grow">
          Состояние проверяется раз в минуту, новое подключение — после сохранения. Пока подключение недоступно, его
          инструменты не предлагаются модели.
        </p>
        <button onClick={props.refresh}>Обновить</button>
        <button class="primary" onClick={() => setAdding(true)}>
          Добавить подключение
        </button>
      </div>
      <For each={ids()}>{(id) => <Connection id={id} guard={props.guard} />}</For>
      <Show when={adding()}>
        <ConnectionDialog guard={props.guard} onClose={() => setAdding(false)} />
      </Show>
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
        <p class="bad pad">Ошибка проверки: {healthError(health()[props.id]?.error)}</p>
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
      <Show when={["http", "mcp"].includes(c().type) && c().plugin && getPath(cfg, at(c().plugin, props.id))}>
        <HttpConnectionEditor plugin={c().plugin} id={props.id} guard={props.guard} />
      </Show>
    </details>
  );
}

const KINDS = [
  { type: "http", title: "HTTP API", text: "Веб-сервис с JSON API: инструменты обращаются к нему запросами по шаблону." },
  { type: "mcp", title: "MCP-сервер", text: "Сервер сам сообщает свои инструменты; их остаётся отметить и добавить в навык." },
  { type: "home_assistant", title: "Home Assistant", text: "Умный дом: свет, выключатели, устройства, сцены и скрипты." },
  { type: "open_meteo", title: "Погода Open-Meteo", text: "Прогноз без ключа для домашнего места и любого города." },
  { type: "rss", title: "Новости RSS", text: "Ленты новостей для сводки «что нового»." },
  { type: "radio", title: "Радио", text: "Интернет-радиостанции в формате HLS." },
];
// Built-in plugins own these; each exists at most once, at its fixed place.
const builtinKind = (type) => !!ROWS[type];
const configured = (type) => !!getPath(cfg, ROWS[type][0].path);

/** «Добавить подключение»: a type, then its form. `plugin` fixes the user plugin. */
export function ConnectionDialog(props) {
  const [type, setType] = createSignal(null);
  const kind = () => KINDS.find((k) => k.type === type());
  return (
    <Modal title={kind() ? `Новое подключение: ${kind().title}` : "Новое подключение"} class="wide" onClose={props.onClose}>
      <Show when={type()} keyed fallback={<KindPicker plugin={props.plugin} onPick={setType} />}>
        {(t) =>
          builtinKind(t) ? (
            <BuiltinForm type={t} onBack={() => setType(null)} onClose={props.onClose} />
          ) : (
            <UserForm type={t} plugin={props.plugin} guard={props.guard} onBack={() => setType(null)} onClose={props.onClose} />
          )
        }
      </Show>
    </Modal>
  );
}

function KindPicker(props) {
  let box;
  focusFirst(() => box);
  return (
    <div class="picks" ref={box}>
      <For each={KINDS.filter((k) => !props.plugin || !builtinKind(k.type))}>
        {(k) => {
          const done = () => builtinKind(k.type) && configured(k.type);
          return (
            <button type="button" class="pick" disabled={done()} onClick={() => props.onPick(k.type)}>
              <b>{k.title}</b>
              <span>{k.text}</span>
              <Show when={done()}>
                <em>уже настроено — меняется в его карточке</em>
              </Show>
            </button>
          );
        }}
      </For>
    </div>
  );
}

function Back(props) {
  return (
    <button type="button" class="link back" onClick={props.onBack}>
      ← Другой тип
    </button>
  );
}

const urlProblem = (url) => (/^https?:\/\/[^/\s]+/.test(url ?? "") ? "" : "Нужен адрес вида https://сервер/…");

function UserForm(props) {
  let box;
  focusFirst(() => box);
  const mcp = props.type === "mcp";
  const [draft, setDraft] = createStore({ type: props.type, base_url: "" });
  const bind = storeBind(draft, setDraft);
  const [secret, setSecret] = createSignal("");
  const name = createNamed();
  const choice = createPluginChoice({ fixed: props.plugin, fallback: name.shown });
  const [tried, setTried] = createSignal(false);
  const [tools, setTools] = createSignal(null);
  const act = useAction(props.guard);
  const idError = () => idProblem(name.id(), all(cfg, "connections").map((c) => c.id));
  const apply = (c) => {
    choice.apply(c);
    setPath(c, `plugins.${choice.id()}.connections.${name.id()}`, structuredClone(snapshot(draft)));
  };
  const invalid = () => idError() || urlProblem(draft.base_url) || choice.problem();
  const probe = () => {
    setTried(true);
    if (invalid()) return;
    act.run(async () => {
      setTools(null);
      const resp = await api("/api/mcp/tools", { config: merged(apply), connection: name.id(), key: secret() || undefined });
      setTools((await resp.json()).tools);
    });
  };
  const add = (e) => {
    e.preventDefault();
    setTried(true);
    if (invalid()) return;
    act.run(async () => {
      await checkPlugin(apply, choice.id());
      const id = name.id();
      edit(apply);
      if (secret()) setNewConnKeys((k) => void put(k, id, secret()));
      if (tools()) setMcpList(id, tools());
      say({ text: `Подключение «${id}» добавлено. stationd начнёт его проверять после сохранения.` });
      props.onClose();
    });
  };
  return (
    <form class="mform" ref={box} onSubmit={add}>
      <Back onBack={props.onBack} />
      <div class="grid">
        <TitleId named={name} placeholder={mcp ? "Home Assistant MCP" : "Курсы валют"} error={tried() && idError()} />
        <PluginChoice choice={choice} showErrors={tried()} />
      </div>
      <HttpConnectionFields
        bind={bind}
        mcp={mcp}
        secret={{ value: secret, set: setSecret }}
        urlError={tried() && urlProblem(draft.base_url)}
      />
      <Show
        when={mcp}
        fallback={
          <p class="hint">
            Связь проверит stationd после сохранения: состояние появится в карточке подключения, а запросы инструментов
            можно попробовать кнопкой «Проверить» уже в форме инструмента.
          </p>
        }
      >
        <div class="tryout">
          <div class="bar">
            <span class="hint grow">Проверить связь: stationd запросит у сервера список инструментов с этими настройками.</span>
            <button type="button" disabled={act.busy()} onClick={probe}>
              {act.busy() ? "Запрашиваю…" : "Проверить связь"}
            </button>
          </div>
          <Show when={tools()}>
            <p class="alert ok" role="status">
              На связи. Инструментов: {tools().length}
              {tools().length ? `: ${tools().map((t) => t.name).join(", ")}` : ""}.
            </p>
          </Show>
        </div>
      </Show>
      <Actions error={act.error()} busy={act.busy()} onClose={props.onClose} />
    </form>
  );
}

function BuiltinForm(props) {
  let box;
  focusFirst(() => box);
  const [section, ...rows] = ROWS[props.type];
  const [draft, setDraft] = createStore(section.fresh());
  const bind = storeBind(draft, setDraft);
  const [tried, setTried] = createSignal(false);
  const key = (r) => r.path.slice(section.path.length + 1);
  const urlError = () => (props.type === "home_assistant" ? urlProblem(draft.base_url) : "");
  const add = (e) => {
    e.preventDefault();
    setTried(true);
    if (urlError()) return;
    edit((c) => setPath(c, section.path, structuredClone(snapshot(draft))));
    say({ text: "Подключение добавлено. stationd начнёт его проверять после сохранения." });
    props.onClose();
  };
  const field = (r) => {
    const common = {
      label: r.label,
      placeholder: r.placeholder,
      get value() {
        return bind.v(key(r));
      },
      onValue: bind.set(key(r)),
    };
    if (r.kind === "num") return <Num {...common} />;
    if (r.kind === "lines") return <Lines {...common} class="wide" rows={3} />;
    if (r.kind === "pairs") return <Pairs {...common} class="wide" rows={4} />;
    return <Text {...common} error={key(r) === "base_url" && tried() && urlError()} />;
  };
  return (
    <form class="mform" ref={box} onSubmit={add}>
      <Back onBack={props.onBack} />
      <Show when={section.help}>
        <p class="hint">{section.help}</p>
      </Show>
      <div class="grid">
        <For each={rows}>
          {(r) => (
            <div class={["fh", { wide: ["lines", "pairs"].includes(r.kind) }]}>
              {field(r)}
              <Show when={r.help}>
                <span class="hint">{r.help}</span>
              </Show>
            </div>
          )}
        </For>
      </div>
      <Actions onClose={props.onClose} />
    </form>
  );
}
