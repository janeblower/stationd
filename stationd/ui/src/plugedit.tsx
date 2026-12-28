import type { JSX } from "@solidjs/web";
import type { StoreSetter } from "solid-js";
import { createSignal, For, Show, snapshot } from "solid-js";
import { apiJson, errorMessage, isAuthError, parseJson } from "./api.ts";
import { ask } from "./dialog.tsx";
import { Area, Check, Json, Lines, ListEditor, More, Num, Pairs, ParamsEditor, Pick, Text } from "./fields.tsx";
import { FILLER_CATEGORIES, FILLER_LABELS } from "./fillers.tsx";
import {
  CONNECTION_STATES,
  all,
  blockers,
  connectionState,
  connectionTitle,
  health,
  missing,
  plugins,
  setMcpList,
  skillsUsing,
} from "./model.ts";
import { href } from "./nav.ts";
import { highlight } from "./rhai.ts";
import { cfg, connKeys, edit, getPath, newConnKeys, prune, put, setNewConnKeys, setPath } from "./state.ts";
import type {
  ConnectionAuth,
  FillerPickValue,
  GuardFn,
  JsonSchemaObject,
  JsonValue,
  McpToolsResponse,
  PluginConnectionView,
  PluginToolView,
  RhaiCheckResponse,
  SkillConfig,
  StationConfig,
  ToolKind,
  ToolTestResponse,
} from "./types.ts";

const METHODS: ReadonlyArray<string> = ["GET", "POST", "PUT", "PATCH", "DELETE"];
const FILLER_OPTIONS: ReadonlyArray<FillerPickValue> = [...FILLER_CATEGORIES, "none"];

const at = (...parts: ReadonlyArray<string>): string => ["plugins", ...parts].join(".");

export type FieldBind<T = unknown> = {
  v: (...k: ReadonlyArray<string>) => JsonValue | undefined;
  set: (...k: ReadonlyArray<string>) => (value: JsonValue | undefined) => void;
  mut: (fn: (target: T) => void) => void;
};

/** Reads and writes fields under `base` in the config being edited. */
export function cfgBind<T = SkillConfig>(base: string, pick?: (c: StationConfig) => T | undefined): FieldBind<T> {
  return {
    v: (...k) => getPath(cfg, [base, ...k].join(".")),
    set:
      (...k) =>
      (value) =>
        edit((c) => setPath(c, [base, ...k].join("."), value)),
    mut: (fn) =>
      edit((c) => {
        const target = pick?.(c);
        if (target !== undefined) {
          fn(target);
        }
      }),
  };
}

/** The same over a dialog's draft store, before anything lands in the config. */
export function storeBind<T extends object>(store: T, setStore: StoreSetter<T>): FieldBind<T> {
  return {
    v: (...k) => getPath(store, k.join(".")),
    set:
      (...k) =>
      (value) =>
        setStore((d) => setPath(d, k.join("."), value)),
    mut: (fn) => setStore(fn),
  };
}

function asString(v: JsonValue | undefined): string | undefined {
  return typeof v === "string" ? v : undefined;
}

function asNumber(v: JsonValue | undefined): number | undefined {
  return typeof v === "number" ? v : undefined;
}

function asBool(v: JsonValue | undefined): boolean | undefined {
  return typeof v === "boolean" ? v : undefined;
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

function asAuth(v: JsonValue | undefined): ConnectionAuth | undefined {
  if (typeof v !== "object" || v === null || Array.isArray(v)) {
    return undefined;
  }
  return {
    header: typeof v.header === "string" ? v.header : undefined,
    scheme: typeof v.scheme === "string" ? v.scheme : undefined,
  };
}

function asSchema(v: JsonValue | undefined): JsonSchemaObject | undefined {
  if (typeof v !== "object" || v === null || Array.isArray(v)) {
    return undefined;
  }
  const properties: Record<string, { type?: string; description?: string; [key: string]: JsonValue | undefined }> = {};
  const rawProps = v.properties;
  if (typeof rawProps === "object" && rawProps !== null && !Array.isArray(rawProps)) {
    for (const [k, prop] of Object.entries(rawProps)) {
      if (typeof prop === "object" && prop !== null && !Array.isArray(prop)) {
        properties[k] = {
          ...prop,
          type: typeof prop.type === "string" ? prop.type : undefined,
          description: typeof prop.description === "string" ? prop.description : undefined,
        };
      }
    }
  }
  const required = Array.isArray(v.required) ? v.required.filter((x): x is string => typeof x === "string") : undefined;
  return {
    ...v,
    type: typeof v.type === "string" ? v.type : undefined,
    properties,
    required,
  };
}

function asFillerPick(v: JsonValue | undefined): FillerPickValue | "" | undefined {
  if (v === undefined || v === "" || v === "search" || v === "music" || v === "action" || v === "generic" || v === "none") {
    return v;
  }
  return undefined;
}

export const httpConnections = (): Array<PluginConnectionView> => all(cfg, "connections").filter((c) => c.type === "http");

export const RHAI_TEMPLATE = `// args — аргументы от модели. Что скрипт вернёт (строку или карту), получит модель.
let t = now();
\`Сейчас \${t.time}\`
`;

/** Whether stationd lets this page change scripts: over HTTPS or from the speaker itself. */
export const scriptsEditable = (): boolean =>
  location.protocol === "https:" || ["localhost", "127.0.0.1", "[::1]"].includes(location.hostname);

export const NO_TLS =
  "Панель открыта без HTTPS: stationd не сохранит новый или изменённый скрипт и не запустит проверку. Откройте " +
  "панель по https:// или через ssh -L с колонки.";

function SecretBadge(props: { id: string }): JSX.Element {
  const state = (): readonly [string, string] =>
    newConnKeys[props.id] ? ["warn", "будет заменён"] : connKeys[props.id] ? ["ok", "задан"] : ["bad", "не задан"];
  return <span class={["badge", state()[0]]}>секрет {state()[1]}</span>;
}

type HttpConnectionFieldsProps = {
  bind: FieldBind<unknown>;
  mcp?: boolean;
  urlError?: string | false;
  secret: { value: () => string | undefined; set: (value: string) => void };
  badge?: JSX.Element;
};

/** Fields of an `http` or `mcp` connection; `secret` is the write-only key typed here. */
export function HttpConnectionFields(props: HttpConnectionFieldsProps): JSX.Element {
  const { v, set } = props.bind;
  const host = (): string => {
    try {
      return new URL(asString(v("base_url")) ?? "").hostname;
    } catch {
      return "";
    }
  };
  return (
    <>
      <div class="grid">
        <Text
          class="wide"
          label={props.mcp ? "Адрес MCP-сервера" : "Базовый адрес"}
          placeholder={props.mcp ? "http://homeassistant.local:8123/api/mcp" : "https://api.example.com/v1"}
          value={asString(v("base_url"))}
          error={props.urlError}
          onValue={set("base_url")}
        />
        <Lines
          label="Разрешённые хосты"
          rows={2}
          placeholder={host() || "api.example.com"}
          value={asStringArray(v("allowed_hosts"))}
          onValue={set("allowed_hosts")}
        />
        <Show when={!props.mcp}>
          <Text label="Путь проверки" placeholder="/health" value={asString(v("health_path"))} onValue={set("health_path")} />
        </Show>
        <div class="chips wide">
          <Check
            label="Разрешить домашнюю сеть"
            value={asBool(v("allow_private"))}
            onValue={(on) => set("allow_private")(on || undefined)}
          />
          <Check
            label="Нужна авторизация"
            value={Boolean(v("auth"))}
            onValue={(on) => set("auth")(on ? { header: "Authorization", scheme: "Bearer" } : undefined)}
          />
        </div>
        <Show when={asAuth(v("auth"))}>
          {(auth) => (
            <>
              <Text label="Заголовок" placeholder="Authorization" value={auth().header} onValue={set("auth", "header")} />
              <Text label="Схема" placeholder="Bearer" value={auth().scheme} onValue={set("auth", "scheme")} />
              <Text
                type="password"
                label={props.badge ? "Новый секрет" : "Секрет"}
                placeholder={props.badge ? "не менять" : "токен или ключ"}
                value={props.secret.value()}
                onValue={(val) => props.secret.set(val.trim())}
              />
              <Show when={props.badge}>
                <div class="fbadge">{props.badge}</div>
              </Show>
            </>
          )}
        </Show>
      </div>
      <Show when={asBool(v("allow_private"))}>
        <p class="alert warn">
          Инструменты этого подключения смогут обращаться к адресам домашней сети: роутеру, NAS, самой колонке. Включайте, только если
          сервер — ваш и стоит дома.
        </p>
      </Show>
      <More>
        {props.mcp
          ? "stationd говорит с сервером по MCP Streamable HTTP: сначала ревизией 2026-07-28, а со старым сервером — через " +
            "initialize и сессию. Подключение на связи, пока сервер отдаёт список инструментов; список обновляется раз в " +
            "минуту и по уведомлению сервера. Описания инструментов пишет сервер: модель получает их с пометкой, что это " +
            "слова внешнего сервера, не длиннее 600 знаков. Для Home Assistant: адрес …/api/mcp, авторизация Bearer, " +
            "секрет — долгоживущий токен. Хосты и домашняя сеть — как у HTTP-подключений; секрет хранится на колонке и " +
            "не попадает в экспорт."
          : "Хосты — те, к которым инструменты могут обращаться; пусто — только хост базового адреса. Путь проверки должен " +
            "отвечать 2xx; без него подключение на связи, если базовый адрес отвечает на HEAD без ошибки 5xx. Секрет " +
            "хранится в файле на колонке, сюда не возвращается и не попадает в экспорт пакета; схема «Bearer» даёт " +
            "заголовок «Bearer секрет», пустая схема — один секрет."}
      </More>
    </>
  );
}

export function HttpConnectionEditor(props: { plugin: string; id: string; guard: GuardFn }): JSX.Element {
  const bind = cfgBind(at(props.plugin, "connections", props.id));
  const mcp = (): boolean => bind.v("type") === "mcp";
  const remove = async (): Promise<void> => {
    const yes = await ask({
      title: `Удалить подключение «${props.id}»?`,
      text: "Его инструменты перестанут проходить проверку. Удаление вступит в силу после сохранения.",
      action: "Удалить",
    });
    if (!yes) {
      return;
    }
    setNewConnKeys((k) => {
      delete k[props.id];
    });
    edit((c) => {
      const conns = c.plugins?.[props.plugin]?.connections;
      if (conns) {
        delete conns[props.id];
      }
      prune(c, at(props.plugin, "connections"));
    });
  };
  return (
    <div class="pad">
      <HttpConnectionFields
        bind={bind}
        mcp={mcp()}
        secret={{
          value: () => newConnKeys[props.id],
          set: (val) => setNewConnKeys((k) => void put(k, props.id, val)),
        }}
        badge={<SecretBadge id={props.id} />}
      />
      <Show when={mcp()}>
        <McpList id={props.id} guard={props.guard} />
      </Show>
      <div class="bar end">
        <button type="button" class="ghost danger" onClick={() => void remove()}>
          Удалить подключение…
        </button>
      </div>
    </div>
  );
}

const PLACEHOLDER_HINT =
  "{параметр} в пути, запросе и заголовках заменяется значением аргумента; в пути и запросе оно кодируется для URL, " +
  'так что «/» или «?» в аргументе не меняют адрес. В теле строка, состоящая ровно из "{параметр}", становится ' +
  "JSON-значением аргумента (число остаётся числом), а внутри текста — частью строки. Пустой необязательный " +
  "аргумент убирает пару запроса, заголовок или поле тела. Результат — JSON-указатель вроде /rates/{to}; без него " +
  "модель получает всё тело, обрезанное до 4000 знаков.";

/** Asks, then deletes a user tool and takes it out of every skill; true when deleted. */
export async function removeTool(plugin: string, name: string): Promise<boolean> {
  const yes = await ask({ title: `Удалить инструмент «${name}»?`, text: "Навыки перестанут его предлагать.", action: "Удалить" });
  if (!yes) {
    return false;
  }
  edit((c) => {
    const tools = c.plugins?.[plugin]?.tools;
    if (tools) {
      delete tools[name];
    }
    prune(c, at(plugin, "tools"));
    for (const p of Object.values(c.plugins ?? {})) {
      for (const s of Object.values(p.skills ?? {})) {
        if (s.tools) {
          s.tools = s.tools.filter((t) => t !== name);
        }
        if (s.pinned) {
          delete s.pinned[name];
        }
        if (s.pinned && Object.keys(s.pinned).length === 0) {
          delete s.pinned;
        }
      }
    }
  });
  return true;
}

/** An `ha_script` tool: its parameters come from the script's fields in HA. */
export function ScriptToolEditor(props: { plugin: string; name: string }): JSX.Element {
  const path = (...k: ReadonlyArray<string>): string => at(props.plugin, "tools", props.name, ...k);
  const v = (...k: ReadonlyArray<string>): JsonValue | undefined => getPath(cfg, path(...k));
  const set =
    (...k: ReadonlyArray<string>) =>
    (value: JsonValue | undefined): void =>
      edit((c) => setPath(c, path(...k), value));
  return (
    <div class="pad">
      <div class="grid">
        <Area label="Описание для модели" rows={3} value={asString(v("description"))} onValue={set("description")} />
        <Json class="wide" label="Параметры (из полей скрипта)" rows={6} value={v("parameters")} onValue={set("parameters")} />
        <Text label="Скрипт" value={`script.${asString(v("implementation", "script")) ?? ""}`} readOnly onValue={() => {}} />
        <Check
          label="Ждать ответ скрипта"
          value={Boolean(v("implementation", "response"))}
          onValue={(on) => set("implementation", "response")(on || undefined)}
        />
      </div>
      <More>
        Без ответа скрипт запускается через script.turn_on и работает дальше сам, а модель сразу узнаёт, что он запущен. С ответом stationd
        ждёт конца скрипта (не дольше таймаута инструмента) и отдаёт модели то, что скрипт вернул через stop с response_variable. Повторный
        импорт обновит параметры, а описание — только если вы его не меняли.
      </More>
      <FillerPick bind={cfgBind(at(props.plugin, "tools", props.name))} />
    </div>
  );
}

/** The filler said while the tool runs; unset, it follows from the kind of tool. */
export function FillerPick(props: { bind: FieldBind<unknown> }): JSX.Element {
  return (
    <div class="grid">
      <Pick
        label="Фраза, пока работает"
        empty="по виду инструмента"
        options={FILLER_OPTIONS}
        labels={FILLER_LABELS}
        value={asFillerPick(props.bind.v("filler"))}
        onValue={props.bind.set("filler")}
      />
    </div>
  );
}

type CodeAreaProps = {
  class?: string;
  label: string;
  value?: string;
  readOnly?: boolean;
  rows?: number;
  error?: string;
  errorLine?: number;
  onValue?: (value: string) => void;
};

/** A monospace editor with line numbers; `errorLine` is marked in the gutter. */
export function CodeArea(props: CodeAreaProps): JSX.Element {
  let gutter: HTMLPreElement | undefined;
  let layer: HTMLPreElement | undefined;
  const numbers = (): Array<number> => Array.from({ length: Math.max(1, (props.value ?? "").split("\n").length) }, (_, i) => i + 1);
  return (
    <div class={["f", "wide", props.class]}>
      <span>{props.label}</span>
      <div class={["code", { ro: props.readOnly }]}>
        <pre class="gutter" ref={gutter} aria-hidden="true">
          <For each={numbers()}>{(n) => <span class={{ bad: n === props.errorLine }}>{n}</span>}</For>
        </pre>
        <div class="ed">
          <pre class="hl" ref={layer} aria-hidden="true" innerHTML={highlight(props.value ?? "")} />
          <textarea
            aria-label={props.label}
            spellcheck={false}
            wrap="off"
            rows={props.rows ?? 14}
            value={props.value ?? ""}
            readonly={props.readOnly}
            onInput={(e) => props.onValue?.(e.currentTarget.value)}
            onScroll={(e) => {
              if (gutter) {
                gutter.scrollTop = e.currentTarget.scrollTop;
              }
              if (layer) {
                layer.scrollTop = e.currentTarget.scrollTop;
                layer.scrollLeft = e.currentTarget.scrollLeft;
              }
            }}
          />
        </div>
      </div>
      <Show when={props.error}>
        <em class="bad">{props.error}</em>
      </Show>
    </div>
  );
}

const HOST_API =
  "args — аргументы; http(подключение, метод, путь или URL, #{запрос}, тело или ()) → #{status, body}; " +
  "connection(id), connection_error(id), connection_fail(id, причина); " +
  "ha_state, ha_call, ha_entities, ha_services, ha_phones, ha_notify, ha_todo_items/add/remove; " +
  "schedule_timer/reminder/alarm/list/cancel/pause/resume/sleep/sleep_clear; player_play/pause/stop; " +
  "volume_get/set/mute; whisper_set/once; sound_noises, sound_url; rss_fetch; skill_settings(id); " +
  "store_get/store_set — память пакета; json_encode; log(текст); now() → #{unix, unix_ms, date, time, hour, minute, weekday}. " +
  "Подробно — docs/rhai-host.md; встроенные инструменты на вкладке «Инструменты» — готовые примеры.";

const BUILTIN_REACH = new Set(["open_meteo", "rss", "radio"]);

const rhaiReachable = (): Array<string> => [
  ...httpConnections().map((c) => c.id),
  ...all(cfg, "connections").flatMap((c) => (BUILTIN_REACH.has(c.id) && c.configured ? [c.id] : [])),
  ...(all(cfg, "connections").some((c) => c.id === "home_assistant") ? ["home_assistant"] : []),
  "device",
];

/** Fields of a `rhai` tool: a script that reaches only the connections it uses. */
export function RhaiToolFields(props: { bind: FieldBind<unknown>; descriptionError?: string | false }): JSX.Element {
  const { v, set } = props.bind;
  const [problem, setProblem] = createSignal<RhaiCheckResponse | null>(null);
  let timer: ReturnType<typeof setTimeout> | undefined;
  const compile = (script: string): void => {
    clearTimeout(timer);
    timer = setTimeout(() => {
      void apiJson<RhaiCheckResponse>("/api/rhai/check", { script }).then(
        (res) => setProblem(res),
        () => setProblem(null),
      );
    }, 400);
  };
  const setScript = (script: string): void => {
    set("implementation", "script")(script);
    compile(script);
  };
  compile(asString(v("implementation", "script")) ?? "");
  const uses = (): Array<string> => asStringArray(v("uses")) ?? [];
  const toggleUse = (id: string, on: boolean): void => {
    const rest = uses().filter((u) => u !== id);
    set("uses")(on ? [...rest, id] : rest.length > 0 ? rest : undefined);
  };
  return (
    <>
      <Show when={!scriptsEditable()}>
        <p class="alert warn">{NO_TLS}</p>
      </Show>
      <div class="grid">
        <Area
          label="Описание для модели"
          rows={3}
          value={asString(v("description"))}
          error={props.descriptionError}
          onValue={set("description")}
        />
        <ParamsEditor value={asSchema(v("parameters"))} onValue={(schema) => set("parameters")(schema)} />
        <Num
          label="Таймаут, мс"
          placeholder="как у всех инструментов"
          value={asNumber(v("implementation", "timeout_ms"))}
          onValue={set("implementation", "timeout_ms")}
        />
      </div>
      <p class="hint">Подключения, к которым скрипт может обращаться (остальные ему недоступны):</p>
      <div class="chips">
        <For each={rhaiReachable()}>
          {(id) => <Check label={connectionTitle(cfg, id)} value={uses().includes(id)} onValue={(on) => toggleUse(id, on)} />}
        </For>
      </div>
      <CodeArea
        label="Скрипт Rhai"
        value={asString(v("implementation", "script"))}
        onValue={setScript}
        error={problem()?.error}
        errorLine={problem()?.line}
      />
      <More label="Что доступно скрипту">
        <p>{HOST_API}</p>
        <p>
          Скрипт работает в песочнице: не больше миллиона операций и таймаута инструмента, строки до 64 КБ, массивы до 4096, карты до 1024
          элементов, 32 вызова внешних функций; eval, модули и файлы недоступны. Секреты подключений скрипт не видит: stationd добавляет их
          сам.
        </p>
      </More>
    </>
  );
}

/** Fields of an `http` tool: a request template to one http connection. */
export function HttpToolFields(props: { bind: FieldBind<unknown>; descriptionError?: string | false }): JSX.Element {
  const { v, set } = props.bind;
  const impl = (k: string): JsonValue | undefined => v("implementation", k);
  const setImpl = (k: string) => set("implementation", k);
  return (
    <>
      <div class="grid">
        <Area
          label="Описание для модели"
          rows={3}
          placeholder="Что делает инструмент и когда его вызывать"
          value={asString(v("description"))}
          error={props.descriptionError}
          onValue={set("description")}
        />
        <ParamsEditor value={asSchema(v("parameters"))} onValue={(schema) => set("parameters")(schema)} />
        <Pick
          label="Подключение"
          options={httpConnections().map((c) => c.id)}
          value={asStringArray(v("uses"))?.[0]}
          onValue={(id) => set("uses")([id])}
        />
        <Pick label="Метод" options={METHODS} value={asString(impl("method")) ?? "GET"} onValue={setImpl("method")} />
        <Text label="Путь или адрес" placeholder="/v6/latest/{base}" value={asString(impl("url"))} onValue={setImpl("url")} />
        <Pairs
          label="Параметры запроса"
          what="имя = значение"
          rows={2}
          placeholder="symbols = {to}"
          value={asStringMap(impl("query"))}
          onValue={setImpl("query")}
        />
        <Pairs
          label="Заголовки"
          what="заголовок = значение"
          rows={2}
          placeholder="Accept-Language = ru"
          value={asStringMap(impl("headers"))}
          onValue={setImpl("headers")}
        />
        <Json
          class="wide"
          label="Тело (JSON-шаблон)"
          rows={3}
          placeholder={'{"text": "{text}", "amount": "{amount}"}'}
          value={impl("body")}
          onValue={setImpl("body")}
        />
        <Text label="Результат (JSON-указатель)" placeholder="/rates/{to}" value={asString(impl("result"))} onValue={setImpl("result")} />
        <Num
          label="Таймаут, мс"
          placeholder="как у всех инструментов"
          value={asNumber(impl("timeout_ms"))}
          onValue={setImpl("timeout_ms")}
        />
        <Num label="Предел ответа, байт" placeholder="262144" value={asNumber(impl("max_bytes"))} onValue={setImpl("max_bytes")} />
      </div>
      <More label="Как подставляются параметры">{PLACEHOLDER_HINT}</More>
    </>
  );
}

/** The tools an MCP server lists, fetched now with the edited connection. */
function McpList(props: { id: string; guard: GuardFn }): JSX.Element {
  const tools = (): Array<PluginToolView> => all(cfg, "tools").filter((t) => t.kind === "mcp" && t.uses[0] === props.id);
  const [busy, setBusy] = createSignal(false);
  const refresh = (): Promise<void> =>
    props.guard(async () => {
      setBusy(true);
      try {
        const res = await apiJson<McpToolsResponse>("/api/mcp/tools", {
          config: snapshot(cfg),
          connection: props.id,
          key: newConnKeys[props.id],
        });
        setMcpList(props.id, res.tools);
      } finally {
        setBusy(false);
      }
    });
  return (
    <div class="tryout">
      <div class="bar">
        <span class="hint grow">
          Инструменты сервера: {tools().filter((t) => !t.missing).length || "нет"}. Добавляйте их в навыки, проверить — в{" "}
          <a href="#skills/tools">инструментах</a>.
        </span>
        <button type="button" disabled={busy()} onClick={() => void refresh()}>
          {busy() ? "Запрашиваю…" : "Обновить список"}
        </button>
      </div>
      <For each={tools()}>{(t) => <McpToolInfo tool={t} />}</For>
    </div>
  );
}

export function McpToolInfo(props: { tool: PluginToolView }): JSX.Element {
  return (
    <div class="about">
      <span>
        <code class="name">{props.tool.name}</code>{" "}
        <Show when={props.tool.missing}>
          <span class="badge bad">{props.tool.missing === "gone" ? "нет на сервере" : "не получен"}</span>
        </Show>
        <Show when={props.tool.title}>
          <b>{props.tool.title}</b>
        </Show>
      </span>
      <Show when={props.tool.description}>
        <span class="hint">{props.tool.description}</span>
      </Show>
      <Show when={props.tool.parameters}>
        <details>
          <summary class="hint">Схема параметров ({props.tool.remote})</summary>
          <pre class="raw">{JSON.stringify(props.tool.parameters, null, 2)}</pre>
        </details>
      </Show>
    </div>
  );
}

/** «Проверить» for an MCP tool: one call with the edited connection. */
export function McpTryOut(props: { tool: PluginToolView; guard: GuardFn }): JSX.Element {
  return <TryOut name={props.tool.name} params={props.tool.params} conn={props.tool.uses[0]} guard={props.guard} />;
}

type TryOutProps = {
  plugin?: string;
  name: string;
  params?: ReadonlyArray<string>;
  conn?: string;
  secret?: string;
  config?: () => StationConfig;
  guard: GuardFn;
  rhai?: boolean;
  disabled?: boolean;
};

const formatShown = (v: JsonValue | undefined): string => (typeof v === "string" ? v : JSON.stringify(v, null, 2));

/** One real run of a tool; `config` (a function) stands for the edited config, as in a dialog. */
export function TryOut(props: TryOutProps): JSX.Element {
  const params = (): ReadonlyArray<string> => {
    if (props.params) {
      return props.params;
    }
    if (!props.plugin) {
      return [];
    }
    const raw = getPath(cfg, at(props.plugin, "tools", props.name, "parameters", "properties"));
    return raw && typeof raw === "object" && !Array.isArray(raw) ? Object.keys(raw) : [];
  };
  const [args, setArgs] = createSignal("");
  const [out, setOut] = createSignal<ToolTestResponse | null>(null);
  const [busy, setBusy] = createSignal(false);
  const run = async (): Promise<void> => {
    let parsed: JsonValue;
    try {
      parsed = parseJson<JsonValue>(args().trim() || "{}");
    } catch {
      setOut({ error: "Тестовые аргументы — не JSON" });
      return;
    }
    const conn = props.conn ?? (props.plugin ? asStringArray(getPath(cfg, at(props.plugin, "tools", props.name, "uses")))?.[0] : undefined);
    setBusy(true);
    try {
      const res = await apiJson<ToolTestResponse>("/api/tools/test", {
        config: props.config?.() ?? snapshot(cfg),
        tool: props.name,
        arguments: parsed,
        key: props.secret ?? (conn ? newConnKeys[conn] : undefined),
      });
      setOut(res);
    } catch (error) {
      if (isAuthError(error)) {
        void props.guard(() => Promise.reject(error));
      } else {
        setOut({ error: errorMessage(error) });
      }
    } finally {
      setBusy(false);
    }
  };
  return (
    <div class="tryout">
      <Area
        label="Тестовые аргументы (JSON)"
        rows={2}
        placeholder={JSON.stringify(Object.fromEntries(params().map((p) => [p, "…"])))}
        value={args()}
        onValue={setArgs}
      />
      <div class="bar">
        <span class="hint grow">
          {props.rhai
            ? "Скрипт выполняется один раз с правками из формы: запросы и вызовы Home Assistant — по-настоящему, громкость и таймеры только пишутся в журнал."
            : props.params
              ? "Инструмент вызывается на сервере по-настоящему, один раз, с правками из формы; секрет в выводе скрыт."
              : "Запрос уходит один раз с правками из формы, ещё не сохранёнными; секрет в выводе скрыт."}
        </span>
        <button type="button" class="primary" disabled={busy() || props.disabled} onClick={() => void run()}>
          {busy() ? "Проверяю…" : "Проверить"}
        </button>
      </div>
      <Show when={out()}>
        {(res) => (
          <dl class="facts" aria-live="polite">
            <Show when={res().request}>
              {(req) => (
                <div>
                  <dt>Запрос</dt>
                  <dd>
                    <pre class="raw">
                      {[
                        `${req().method} ${req().url ?? req().name ?? ""}`,
                        ...Object.entries(req().headers ?? {}).map(([k, val]) => `${k}: ${val}`),
                        ...(req().body === undefined ? [] : ["", formatShown(req().body)]),
                        ...(req().arguments === undefined ? [] : ["", formatShown(req().arguments)]),
                      ].join("\n")}
                    </pre>
                  </dd>
                </div>
              )}
            </Show>
            <Show when={res().status}>
              <div>
                <dt>Статус</dt>
                <dd>{res().status}</dd>
              </div>
            </Show>
            <Show when={res().elapsed_ms !== undefined}>
              <div>
                <dt>Время</dt>
                <dd>{res().elapsed_ms} мс</dd>
              </div>
            </Show>
            <Show when={res().logs?.length}>
              <div>
                <dt>Журнал скрипта</dt>
                <dd>
                  <pre class="raw">{res().logs?.join("\n")}</pre>
                </dd>
              </div>
            </Show>
            <div>
              <dt>{res().error ? "Ошибка" : "Модель получит"}</dt>
              <dd>
                <Show when={res().error} fallback={<pre class="raw">{formatShown(res().result)}</pre>}>
                  <span class="bad">{res().error}</span>
                </Show>
              </dd>
            </div>
          </dl>
        )}
      </Show>
    </div>
  );
}

const firstLine = (text: string | undefined): string => (text ?? "").split("\n")[0] ?? "";

/** Tools to choose for a skill: a search, groups by plugin, and the connections each tool needs. */
export function ToolPicker(props: { value: ReadonlyArray<string>; onToggle: (name: string, on: boolean) => void }): JSX.Element {
  const [query, setQuery] = createSignal("");
  const fits = (t: PluginToolView): boolean => {
    const q = query().trim().toLowerCase();
    return !q || [t.name, t.title, t.description].some((x) => x?.toLowerCase().includes(q));
  };
  const groups = () =>
    plugins(cfg).flatMap((p) => {
      const tools = p.tools.filter((t) => (!t.missing || props.value.includes(t.name)) && fits(t));
      return tools.length > 0 ? [{ id: p.id, title: p.title, tools }] : [];
    });
  return (
    <div class="f wide">
      <span>Инструменты · выбрано {props.value.length}</span>
      <input
        type="search"
        placeholder="Найти по имени или описанию"
        aria-label="Найти инструмент"
        value={query()}
        onInput={(e) => setQuery(e.currentTarget.value)}
      />
      <div class="picklist">
        <For each={groups()} keyed={(g) => g.id} fallback={<p class="hint empty">Ничего не найдено.</p>}>
          {(g) => (
            <fieldset>
              <legend>{g().title}</legend>
              <For each={g().tools} keyed={(t) => t.name}>
                {(t) => (
                  <label class="pickrow">
                    <input
                      type="checkbox"
                      checked={props.value.includes(t().name)}
                      onChange={(e) => props.onToggle(t().name, e.currentTarget.checked)}
                    />
                    <span class="about grow">
                      <code class="name">{t().name}</code>
                      <Show when={t().title || t().description}>
                        <span class="hint">{t().title || firstLine(t().description)}</span>
                      </Show>
                    </span>
                    <span class="chips">
                      <For each={t().uses}>
                        {(c) => {
                          const state = () => connectionState(cfg, c);
                          return (
                            <span
                              class={["badge", { ok: state() === "up", bad: state() === "down", warn: state() === "off" }]}
                              title={CONNECTION_STATES[state()]}
                            >
                              {connectionTitle(cfg, c)}
                            </span>
                          );
                        }}
                      </For>
                    </span>
                  </label>
                )}
              </For>
            </fieldset>
          )}
        </For>
      </div>
    </div>
  );
}

const tryJson = (raw: string): JsonValue => {
  try {
    return parseJson<JsonValue>(raw);
  } catch {
    return raw;
  }
};

const KIND_NAMES: Record<ToolKind, string> = { http: "запрос", rhai: "скрипт", mcp: "MCP", ha_script: "скрипт Home Assistant" };

/** How a tool works, in a few words: its kind and the connections it reaches. */
export function toolKind(t: PluginToolView): string {
  const kind = t.builtin ? "встроенный" : t.kind ? KIND_NAMES[t.kind] : "";
  const conns = t.kind === "ha_script" ? [] : t.uses.flatMap((u) => (u !== "device" ? [connectionTitle(cfg, u)] : []));
  return [kind, conns.join(", ")].filter(Boolean).join(" · ");
}

export type ToolStatus = {
  dot: "ok" | "bad" | "off";
  text: string;
  error?: string;
};

/** Whether tool `name` can run now, as `{dot, text, error}`; `dot` is a `.dot` class. */
export function toolState(name: string): ToolStatus {
  if (!all(cfg, "tools").some((t) => t.name === name)) {
    return { dot: "bad", text: "нет такого инструмента" };
  }
  const why = missing(cfg, name);
  if (why) {
    return { dot: "bad", text: why };
  }
  const blocked = blockers(cfg, name);
  if (blocked.length > 0) {
    return {
      dot: "bad",
      text: blocked.map((c) => `${connectionTitle(cfg, c)}: ${CONNECTION_STATES[connectionState(cfg, c)]}`).join(", "),
      error: blocked
        .flatMap((c) => {
          const err = health()[c]?.error;
          return err ? [err] : [];
        })
        .join("; "),
    };
  }
  return { dot: "ok", text: "работает" };
}

export function StateText(props: { s: ToolStatus }): JSX.Element {
  return (
    <span class={["state", { bad: props.s.dot === "bad", off: props.s.dot === "off" }]} title={props.s.error ?? ""}>
      <span class={["dot", props.s.dot]} />
      {props.s.text}
    </span>
  );
}

/** What a skill is for: when it is needed, example phrases, its prompt. */
export function SkillAbout(props: { bind: FieldBind<SkillConfig> }): JSX.Element {
  const { v, set } = props.bind;
  // Read once: closing the fold while the prompt is being cleared would lose the caret.
  const hadPrompt = Boolean(v("prompt"));
  return (
    <>
      <Area
        label="Когда нужен"
        rows={3}
        placeholder="Курсы валют и пересчёт сумм между валютами"
        value={asString(v("description"))}
        onValue={set("description")}
      />
      <ListEditor
        label="Примеры фраз"
        add="Фраза"
        placeholder="Почём доллар?"
        value={asStringArray(v("examples"))}
        onValue={set("examples")}
      />
      <Show when={(asStringArray(v("tools")) ?? []).includes("ha_call")}>
        <Lines
          label="Домены Home Assistant для ha_call"
          rows={2}
          placeholder="climate"
          value={asStringArray(v("ha_domains"))}
          onValue={set("ha_domains")}
        />
      </Show>
      <details class="sub" open={hadPrompt}>
        <summary>Подсказка модели</summary>
        <Area label="Добавляется в системный промпт, пока навык включён" rows={3} value={asString(v("prompt"))} onValue={set("prompt")} />
      </details>
    </>
  );
}

const X = (): JSX.Element => (
  <svg class="icon" viewBox="0 0 24 24" aria-hidden="true">
    <path d="M6 6l12 12M18 6L6 18" />
  </svg>
);

type SkillToolsProps = {
  bind: FieldBind<SkillConfig>;
  tools?: Array<string>;
  readOnly?: boolean;
  skill?: string;
  open?: boolean;
};

const findToolInfo = (name: string): PluginToolView | undefined => all(cfg, "tools").find((t) => t.name === name);

const schemaType = (tool: string, param: string): string | undefined => {
  const info = findToolInfo(tool);
  return (
    info?.parameters?.properties?.[param]?.type ??
    asString(getPath(cfg, at(info?.plugin ?? "", "tools", tool, "parameters", "properties", param, "type")))
  );
};

/**
 * The tools a skill gives the model: state, pinned parameters, an inline picker.
 * `tools` with `readOnly` shows a built-in skill's list; `skill` is left out of «ещё в».
 */
export function SkillTools(props: SkillToolsProps): JSX.Element {
  const chosen = (): Array<string> => props.tools ?? asStringArray(props.bind.v("tools")) ?? [];
  const [picking, setPicking] = createSignal(Boolean(props.open));
  const toggleTool = (name: string, on: boolean): void =>
    props.bind.mut((s) => {
      const tools = (s.tools ?? []).filter((t) => t !== name);
      if (on) {
        tools.push(name);
      }
      put(s, "tools", tools.length > 0 ? tools : undefined);
      if (!on && s.pinned) {
        delete s.pinned[name];
        prune(s, "pinned");
      }
    });
  const others = (name: string): Array<string> => skillsUsing(cfg, name).flatMap((s) => (s.id !== props.skill ? [s.title] : []));
  const pins = (tool: string): Record<string, string> => {
    const raw = props.bind.v("pinned", tool);
    if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
      return {};
    }
    return Object.fromEntries(
      Object.entries(raw).flatMap(([k, val]): Array<readonly [string, string]> =>
        val === undefined ? [] : [[k, typeof val === "string" ? val : JSON.stringify(val)]],
      ),
    );
  };
  const setPins =
    (tool: string) =>
    (map: Record<string, string> | undefined): void =>
      props.bind.mut((s) => {
        const typed = Object.entries(map ?? {}).map(([k, raw]): readonly [string, JsonValue] => [
          k,
          schemaType(tool, k) === "string" ? raw : tryJson(raw),
        ]);
        setPath(s, `pinned.${tool}`, typed.length > 0 ? Object.fromEntries(typed) : undefined);
        prune(s, "pinned");
      });
  const pinLine = (tool: string): string =>
    Object.entries(pins(tool))
      .map(([k, val]) => `${k} = ${val}`)
      .join(", ");
  const about = (name: string): string => {
    const info = findToolInfo(name);
    const otherSkills = others(name);
    return [info ? toolKind(info) : false, otherSkills.length > 0 ? `ещё в «${otherSkills.join("», «")}»` : false]
      .filter(Boolean)
      .join(" · ");
  };
  return (
    <div class="gives">
      <For each={chosen()} fallback={<p class="empty">Без инструментов навык — только подсказка модели.</p>}>
        {(name) => (
          <div class="li">
            <div class="grow">
              <Show when={findToolInfo(name)} fallback={<code class="tname">{name}</code>}>
                {(info) => (
                  <a href={href("skills", "tool", info().plugin, name)}>
                    <code class="tname">{name}</code>
                  </a>
                )}
              </Show>
              <Show when={about(name)}>
                <div class="hint">{about(name)}</div>
              </Show>
              <Show when={!props.readOnly}>
                <details class="pins">
                  <summary>{pinLine(name) ? `Закреплено: ${pinLine(name)}` : "Закрепить параметры"}</summary>
                  <Pairs
                    label={`Закреплённые параметры ${name}`}
                    what="параметр = значение"
                    rows={2}
                    placeholder={(findToolInfo(name)?.params ?? []).map((p) => `${p} = …`).join("\n") || "параметр = значение"}
                    value={pins(name)}
                    onValue={setPins(name)}
                  />
                </details>
              </Show>
            </div>
            <StateText s={toolState(name)} />
            <Show when={!props.readOnly}>
              <button
                type="button"
                class="ghost icon-btn"
                aria-label={`Убрать ${name} из навыка`}
                title="Убрать из навыка"
                onClick={() => toggleTool(name, false)}
              >
                <X />
              </button>
            </Show>
          </div>
        )}
      </For>
      <Show when={!props.readOnly}>
        <div class="pickbar">
          <Show
            when={picking()}
            fallback={
              <button type="button" aria-expanded="false" onClick={() => setPicking(true)}>
                Выбрать инструменты
              </button>
            }
          >
            <ToolPicker value={chosen()} onToggle={toggleTool} />
            <Show when={!props.open}>
              <button type="button" class="add-item" aria-expanded="true" onClick={() => setPicking(false)}>
                Готово
              </button>
            </Show>
          </Show>
          <More label="Что такое закреплённые параметры">
            Закреплённый параметр модель не видит: stationd подставляет его сам. Если один инструмент закреплён в нескольких включённых
            навыках по-разному, модель получает его отдельно для каждого навыка под именем «инструмент__навык».
          </More>
        </div>
      </Show>
    </div>
  );
}

/** Everything of a skill but its title and id, for the «Новый навык» dialog. */
export function SkillFields(props: { bind: FieldBind<SkillConfig> }): JSX.Element {
  return (
    <>
      <SkillAbout bind={props.bind} />
      <SkillTools bind={props.bind} open />
    </>
  );
}
