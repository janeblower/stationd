import type { JSX } from "@solidjs/web";
import { createSignal, For, Match, Show, Switch, onSettled } from "solid-js";
import "./system.css";
import { apiJson } from "./api.ts";
import { focusElement } from "./dialog.tsx";
import { Area, Check, Lines, Num, Pairs, Pick, Text } from "./fields.tsx";
import { cfg, changes, edit, getPath, prune, savedValue, setPath } from "./state.ts";
import { THEMES, THEME_NAMES, setTheme, theme } from "./theme.ts";
import type { JsonValue, StatusResponse } from "./types.ts";

export type SettingRowDef = {
  path?: string;
  when?: string;
  readOnly?: boolean;
  custom?: "theme" | "tls";
  kind?: "section" | "pick" | "num" | "area" | "pairs" | "lines";
  label: string;
  help?: string;
  placeholder?: string;
  rows?: number;
  options?: ReadonlyArray<string>;
  labels?: Record<string, string>;
  fallback?: string;
  fresh?: () => JsonValue;
};

// Settings that are not part of the phrase path. `when` hides a row until its
// section is on; `readOnly` rows could cut this panel off if edited from it;
// `custom` rows are drawn by the page, not from the config.
const GROUPS: ReadonlyArray<readonly [string, ReadonlyArray<SettingRowDef>]> = [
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
      {
        path: "assistant.phrases_dir",
        label: "Папка готовых фраз",
        placeholder: "phrases",
        help: "служебные фразы звучат из неё без сети",
      },
    ],
  ],
  [
    "Разговор и время",
    [
      {
        path: "assistant.history_turns",
        kind: "num",
        label: "Помнить реплик",
        placeholder: "6",
        help: "последние, для продолжения разговора",
      },
      {
        path: "assistant.history_ttl_s",
        kind: "num",
        label: "Забывать разговор через, с",
        placeholder: "300",
        help: "после паузы начинается заново",
      },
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

const shown = (v: JsonValue | undefined): string =>
  v === undefined
    ? "не задано"
    : Array.isArray(v)
      ? v.join(", ")
      : v !== null && typeof v === "object"
        ? Object.keys(v).join(", ")
        : String(v);

function asString(v: JsonValue | undefined): string | undefined {
  return typeof v === "string" ? v : undefined;
}

function asNumber(v: JsonValue | undefined): number | undefined {
  return typeof v === "number" ? v : undefined;
}

function asStringArray(v: JsonValue | undefined): Array<string> | undefined {
  return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : undefined;
}

function asStringMap(v: JsonValue | undefined): Record<string, string> | undefined {
  if (typeof v !== "object" || v === null || Array.isArray(v)) {
    return undefined;
  }
  const out: Record<string, string> = {};
  for (const [k, val] of Object.entries(v)) {
    if (typeof val === "string") {
      out[k] = val;
    }
  }
  return out;
}

export function Settings(): JSX.Element {
  const [query, setQuery] = createSignal("");
  // undefined while loading, null when /api/status could not be read.
  const [status, setStatus] = createSignal<StatusResponse | null | undefined>(undefined);
  onSettled(() => {
    void apiJson<StatusResponse>("/api/status").then(
      (s) => setStatus(s),
      () => setStatus(null),
    );
  });
  const matches = (s: SettingRowDef): boolean => {
    const q = query().trim().toLocaleLowerCase("ru-RU");
    return !q || [s.path ?? "", s.label, s.help ?? ""].join(" ").toLocaleLowerCase("ru-RU").includes(q);
  };
  const visible = (rows: ReadonlyArray<SettingRowDef>): Array<SettingRowDef> =>
    rows.filter((s) => (!s.when || getPath(cfg, s.when) !== undefined) && matches(s));
  const total = (): number => GROUPS.reduce((n, [, rows]) => n + visible(rows).length, 0);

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
      <Show when={query() && total() === 0}>
        <p class="hint" role="status">
          Ничего не найдено.
        </p>
      </Show>
      <For each={GROUPS}>
        {([title, rows]) => (
          <Show when={visible(rows).length > 0}>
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

const THEME_STEPS: Record<string, number> = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 };

function ThemeRow(): JSX.Element {
  let group: HTMLDivElement | undefined;
  const moveTheme = (e: KeyboardEvent): void => {
    const step = THEME_STEPS[e.key];
    if (!step) {
      return;
    }
    e.preventDefault();
    const i = (THEMES.indexOf(theme()) + step + THEMES.length) % THEMES.length;
    const next = THEMES[i];
    if (next) {
      setTheme(next);
    }
    focusElement(group?.children[i]);
  };
  return (
    <div class="srow">
      <div class="about">
        <b id="theme-l">Тема</b>
      </div>
      <div class="seg" role="radiogroup" aria-labelledby="theme-l" ref={group} onKeyDown={moveTheme}>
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

function TlsRow(props: { status: StatusResponse | null | undefined }): JSX.Element {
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
        <Match when={props.status?.tls}>{(tls) => <code class="fp">{tls().fingerprint}</code>}</Match>
        <Match when={true}>
          <p class="alert warn">Без HTTPS: пароль и сессия передаются по сети открыто</p>
        </Match>
      </Switch>
    </div>
  );
}

/** One setting: label and hint on the left, its control on the right. */
export function Row(props: { s: SettingRowDef }): JSX.Element {
  const s = props.s;
  const path = s.path ?? "";
  const value = (): JsonValue | undefined => getPath(cfg, path);
  const set = (v: JsonValue | undefined): void => edit((c) => setPath(c, path, v));
  const changed = (): boolean => changes().some((p) => p === path || p.startsWith(`${path}.`));
  const toggle = (on: boolean): void =>
    edit((c) => {
      if (on && s.fresh) {
        setPath(c, path, s.fresh());
        return;
      }
      setPath(c, path, undefined);
      prune(c, path);
    });
  return (
    <div class="srow">
      <div class="about">
        <b>{s.label}</b>
        <Show when={s.help}>
          <span class="hint">{s.help}</span>
        </Show>
        <Show when={changed() && s.kind !== "section"}>
          <span class="badge warn">изменено, сейчас: {shown(savedValue(path))}</span>
        </Show>
      </div>
      <Switch fallback={<Text class="bare" label={s.label} value={asString(value())} placeholder={s.placeholder} onValue={set} />}>
        <Match when={s.readOnly}>
          <span class="ro">
            {shown(value())} <span class="hint">· меняется в файле на колонке</span>
          </span>
        </Match>
        <Match when={s.kind === "section"}>
          <Check label={value() ? "Включено" : "Выключено"} value={Boolean(value())} onValue={toggle} />
        </Match>
        <Match when={s.kind === "pick"}>
          <Pick
            class="bare"
            label={s.label}
            options={s.options ?? []}
            labels={s.labels}
            value={asString(value()) ?? s.fallback}
            onValue={set}
          />
        </Match>
        <Match when={s.kind === "num"}>
          <Num class="bare short" label={s.label} value={asNumber(value())} placeholder={s.placeholder} onValue={set} />
        </Match>
        <Match when={s.kind === "area"}>
          <Area class="bare" label={s.label} rows={s.rows} value={asString(value())} placeholder={s.placeholder} onValue={set} />
        </Match>
        <Match when={s.kind === "pairs"}>
          <Pairs class="bare" label={s.label} rows={8} value={asStringMap(value())} placeholder={s.placeholder} onValue={set} />
        </Match>
        <Match when={s.kind === "lines"}>
          <Lines class="bare" label={s.label} rows={8} value={asStringArray(value())} placeholder={s.placeholder} onValue={set} />
        </Match>
      </Switch>
    </div>
  );
}
