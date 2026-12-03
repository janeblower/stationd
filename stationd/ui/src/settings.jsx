import { createSignal, For, Match, Show, Switch } from "solid-js";
import { Area, Check, Lines, Num, Pairs, Text } from "./fields.jsx";
import { Fillers } from "./fillers.jsx";
import { UserVoice } from "./uservoice.jsx";
import { cfg, changes, edit, getPath, prune, savedValue, setPath } from "./state.js";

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
    "Система и доступ",
    [
      { path: "timezone", label: "Часовой пояс", placeholder: "Europe/Moscow", help: "Зона IANA для времени, которое называет ассистент; часы колонки идут в UTC." },
      { path: "tool_timeout_ms", kind: "num", label: "Таймаут инструмента, мс", placeholder: "3000", help: "Медленный инструмент вернёт модели ошибку вместо ответа." },
      { path: "ui.listen", when: "ui", readOnly: true, label: "Адрес панели" },
      { path: "ui.password_file", when: "ui", readOnly: true, label: "Файл пароля панели" },
    ],
  ],
];

const OPEN_BY_DEFAULT = 2;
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
      <p class="hint" aria-live="polite">
        <Show
          when={query()}
          fallback={
            <>
              Подключения настраиваются на странице <a href="#connections">Подключения</a>, навыки — на странице{" "}
              <a href="#skills">Навыки</a>.
            </>
          }
        >
          Найдено настроек: {total()}
        </Show>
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
      <Show when={!query()}>
        <Fillers />
        <UserVoice />
      </Show>
    </section>
  );
}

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
    <div class={["row", { changed: changed() }]}>
      <div class="about">
        <b>{s.label}</b>
        <Show when={s.help}>
          <span class="hint">{s.help}</span>
        </Show>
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
