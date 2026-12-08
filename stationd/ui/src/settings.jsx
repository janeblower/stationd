import { createSignal, For, Match, Show, Switch, onSettled } from "solid-js";
import "./system.css";
import { api } from "./api.js";
import { Area, Check, Lines, Num, Pairs, Pick, Text } from "./fields.jsx";
import { cfg, changes, edit, getPath, prune, savedValue, setPath } from "./state.js";
import { THEMES, THEME_NAMES, setTheme, theme } from "./theme.js";

// Settings that are not part of the phrase path. `when` hides a row until its
// section is on; `readOnly` rows could cut this panel off if edited from it;
// `custom` rows are drawn by the page, not from the config.
const GROUPS = [
  [
    "Ассистент",
    [
      { path: "assistant.system_prompt", kind: "area", rows: 6, label: "Инструкция для модели", help: "получает перед каждым разговором" },
      { path: "assistant.error_phrase", label: "Фраза при сбое", help: "если ни одна модель не ответила" },
      { path: "assistant.no_balance_phrase", label: "Фраза, когда кончились деньги", help: "если у провайдера нулевой баланс" },
      {
        path: "voice.mode",
        kind: "pick",
        options: ["uniproxy", "shadow", "own"],
        labels: { uniproxy: "Через Алису", shadow: "Через Алису, stationd слушает рядом", own: "Сам stationd" },
        fallback: "uniproxy",
        label: "Кто слушает «Алиса»",
        help: "«Сам stationd» глушит Алису; без интернета колонка молчит",
      },
      { path: "assistant.phrases_dir", label: "Папка готовых фраз", placeholder: "phrases", help: "служебные фразы звучат из неё без сети" },
    ],
  ],
  [
    "Разговор и время",
    [
      { path: "assistant.history_turns", kind: "num", label: "Помнить реплик", placeholder: "6", help: "последние, для продолжения разговора" },
      { path: "assistant.history_ttl_s", kind: "num", label: "Забывать разговор через, с", placeholder: "300", help: "после паузы начинается заново" },
      { path: "timezone", label: "Часовой пояс", placeholder: "Europe/Moscow", help: "зона IANA; часы колонки идут в UTC" },
      { path: "tool_timeout_ms", kind: "num", label: "Ждать инструмент, мс", placeholder: "3000", help: "потом модель отвечает без него" },
    ],
  ],
  [
    "Панель",
    [
      { custom: "theme", label: "Тема", help: "светлая тёмная" },
      { custom: "tls", label: "Сертификат HTTPS", help: "отпечаток шифрование" },
      { path: "ui.listen", when: "ui", readOnly: true, label: "Адрес" },
      { path: "ui.password_file", when: "ui", readOnly: true, label: "Файл пароля" },
    ],
  ],
];

const shown = (v) =>
  v === undefined
    ? "не задано"
    : Array.isArray(v)
      ? v.join(", ")
      : v && typeof v === "object"
        ? Object.keys(v).join(", ")
        : String(v);

export function Settings() {
  const [query, setQuery] = createSignal("");
  // undefined while loading, null when /api/status could not be read.
  const [status, setStatus] = createSignal();
  onSettled(() => {
    api("/api/status")
      .then((r) => r.json())
      .then(setStatus, () => setStatus(null));
  });
  const matches = (s) => {
    const q = query().trim().toLocaleLowerCase("ru-RU");
    return !q || [s.path ?? "", s.label, s.help ?? ""].join(" ").toLocaleLowerCase("ru-RU").includes(q);
  };
  const visible = (rows) => rows.filter((s) => (!s.when || getPath(cfg, s.when)) && matches(s));
  const total = () => GROUPS.reduce((n, [, rows]) => n + visible(rows).length, 0);

  return (
    <section>
      <div class="head">
        <h1>Настройки</h1>
        <input
          type="search"
          aria-label="Найти настройку"
          placeholder="Найти настройку"
          value={query()}
          onInput={(e) => setQuery(e.currentTarget.value)}
        />
      </div>
      <Show when={query() && !total()}>
        <p class="hint" role="status">
          Ничего не найдено.
        </p>
      </Show>
      <For each={GROUPS}>
        {([title, rows]) => (
          <Show when={visible(rows).length}>
            <section class="card flush srows" aria-label={title}>
              <header>
                <h2>{title}</h2>
              </header>
              <For each={visible(rows)}>
                {(s) => (
                  <Switch fallback={<Row s={s} />}>
                    <Match when={s.custom === "theme"}>
                      <ThemeRow />
                    </Match>
                    <Match when={s.custom === "tls"}>
                      <TlsRow status={status()} />
                    </Match>
                  </Switch>
                )}
              </For>
            </section>
          </Show>
        )}
      </For>
    </section>
  );
}

function ThemeRow() {
  let group;
  const move = (e) => {
    const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[e.key];
    if (!step) return;
    e.preventDefault();
    const i = (THEMES.indexOf(theme()) + step + THEMES.length) % THEMES.length;
    setTheme(THEMES[i]);
    group.children[i].focus();
  };
  return (
    <div class="srow">
      <div class="about">
        <b id="theme-l">Тема</b>
      </div>
      <div class="seg" role="radiogroup" aria-labelledby="theme-l" ref={group} onKeyDown={move}>
        <For each={THEMES}>
          {(t) => (
            <button
              type="button"
              role="radio"
              aria-checked={theme() === t ? "true" : "false"}
              tabindex={theme() === t ? 0 : -1}
              onClick={() => setTheme(t)}
            >
              {THEME_NAMES[t]}
            </button>
          )}
        </For>
      </div>
    </div>
  );
}

function TlsRow(props) {
  return (
    <div class="srow">
      <div class="about">
        <b>Сертификат HTTPS</b>
        <Show when={props.status?.tls}>
          <span class="hint">сверьте с тем, что показывает браузер</span>
        </Show>
      </div>
      <Switch>
        <Match when={props.status === undefined}>
          <span class="hint">узнаю…</span>
        </Match>
        <Match when={props.status === null}>
          <span class="hint">не удалось узнать</span>
        </Match>
        <Match when={props.status?.tls}>
          <code class="fp">{props.status.tls.fingerprint}</code>
        </Match>
        <Match when={true}>
          <p class="alert warn">Без HTTPS: пароль и сессия передаются по сети открыто</p>
        </Match>
      </Switch>
    </div>
  );
}

/** One setting: label and hint on the left, its control on the right. */
export function Row(props) {
  const s = props.s;
  const value = () => getPath(cfg, s.path);
  const set = (v) => edit((c) => setPath(c, s.path, v));
  const changed = () => changes().some((p) => p === s.path || p.startsWith(`${s.path}.`));
  const toggle = (on) =>
    edit((c) => {
      if (on) return setPath(c, s.path, s.fresh());
      setPath(c, s.path, undefined);
      prune(c, s.path);
    });
  return (
    <div class="srow">
      <div class="about">
        <b>{s.label}</b>
        <Show when={s.help}>
          <span class="hint">{s.help}</span>
        </Show>
        <Show when={changed() && s.kind !== "section"}>
          <span class="badge warn">изменено, сейчас: {shown(savedValue(s.path))}</span>
        </Show>
      </div>
      <Switch fallback={<Text class="bare" label={s.label} value={value()} placeholder={s.placeholder} onValue={set} />}>
        <Match when={s.readOnly}>
          <span class="ro">
            {shown(value())} <span class="hint">· меняется в файле на колонке</span>
          </span>
        </Match>
        <Match when={s.kind === "section"}>
          <Check label={value() ? "Включено" : "Выключено"} value={!!value()} onValue={toggle} />
        </Match>
        <Match when={s.kind === "pick"}>
          <Pick class="bare" label={s.label} options={s.options} labels={s.labels} value={value() ?? s.fallback} onValue={set} />
        </Match>
        <Match when={s.kind === "num"}>
          <Num class="bare short" label={s.label} value={value()} placeholder={s.placeholder} onValue={set} />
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
  );
}
