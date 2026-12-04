import { createSignal, For, Show, snapshot } from "solid-js";
import { AuthError, api } from "./api.js";
import { ask } from "./dialog.jsx";
import { Area, Check, Json, Lines, ListEditor, More, Num, Pairs, ParamsEditor, Pick, Text } from "./fields.jsx";
import { FILLER_CATEGORIES, FILLER_LABELS } from "./fillers.jsx";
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
} from "./model.js";
import { href } from "./nav.js";
import { highlight } from "./rhai.js";
import { cfg, connKeys, edit, getPath, newConnKeys, prune, put, setNewConnKeys, setPath } from "./state.js";

const METHODS = ["GET", "POST", "PUT", "PATCH", "DELETE"];

const at = (...parts) => ["plugins", ...parts].join(".");

/** Reads and writes fields under `base` in the config being edited. */
export const cfgBind = (base) => ({
  v: (...k) => getPath(cfg, [base, ...k].join(".")),
  set: (...k) => (value) => edit((c) => setPath(c, [base, ...k].join("."), value)),
  mut: (fn) => edit((c) => fn(getPath(c, base))),
});

/** The same over a dialog's draft store, before anything lands in the config. */
export const storeBind = (store, setStore) => ({
  v: (...k) => getPath(store, k.join(".")),
  set: (...k) => (value) => setStore((d) => setPath(d, k.join("."), value)),
  mut: (fn) => setStore(fn),
});

export const httpConnections = () => all(cfg, "connections").filter((c) => c.type === "http");

export const RHAI_TEMPLATE = `// args — аргументы от модели. Что скрипт вернёт (строку или карту), получит модель.
let t = now();
\`Сейчас \${t.time}\`
`;

/** Whether stationd lets this page change scripts: over HTTPS or from the speaker itself. */
export const scriptsEditable = () =>
  location.protocol === "https:" || ["localhost", "127.0.0.1", "[::1]"].includes(location.hostname);

export const NO_TLS =
  "Панель открыта без HTTPS: stationd не сохранит новый или изменённый скрипт и не запустит проверку. Откройте " +
  "панель по https:// или через ssh -L с колонки.";

function SecretBadge(props) {
  const state = () => (newConnKeys[props.id] ? ["warn", "будет заменён"] : connKeys[props.id] ? ["ok", "задан"] : ["bad", "не задан"]);
  return <span class={["badge", state()[0]]}>секрет {state()[1]}</span>;
}

/** Fields of an `http` or `mcp` connection; `secret` is the write-only key typed here. */
export function HttpConnectionFields(props) {
  const { v, set } = props.bind;
  const host = () => {
    try {
      return new URL(v("base_url")).hostname;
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
          value={v("base_url")}
          error={props.urlError}
          onValue={set("base_url")}
        />
        <Lines
          label="Разрешённые хосты"
          rows={2}
          placeholder={host() || "api.example.com"}
          value={v("allowed_hosts")}
          onValue={set("allowed_hosts")}
        />
        <Show when={!props.mcp}>
          <Text label="Путь проверки" placeholder="/health" value={v("health_path")} onValue={set("health_path")} />
        </Show>
        <div class="chips wide">
          <Check
            label="Разрешить домашнюю сеть"
            value={v("allow_private")}
            onValue={(on) => set("allow_private")(on || undefined)}
          />
          <Check
            label="Нужна авторизация"
            value={!!v("auth")}
            onValue={(on) => set("auth")(on ? { header: "Authorization", scheme: "Bearer" } : undefined)}
          />
        </div>
        <Show when={v("auth")}>
          <Text label="Заголовок" placeholder="Authorization" value={v("auth")?.header} onValue={set("auth", "header")} />
          <Text label="Схема" placeholder="Bearer" value={v("auth")?.scheme} onValue={set("auth", "scheme")} />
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
        </Show>
      </div>
      <Show when={v("allow_private")}>
        <p class="alert warn">
          Инструменты этого подключения смогут обращаться к адресам домашней сети: роутеру, NAS, самой колонке.
          Включайте, только если сервер — ваш и стоит дома.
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

export function HttpConnectionEditor(props) {
  const bind = cfgBind(at(props.plugin, "connections", props.id));
  const mcp = () => bind.v("type") === "mcp";
  const remove = async () => {
    const yes = await ask({
      title: `Удалить подключение «${props.id}»?`,
      text: "Его инструменты перестанут проходить проверку. Удаление вступит в силу после сохранения.",
      action: "Удалить",
    });
    if (!yes) return;
    setNewConnKeys((k) => void delete k[props.id]);
    edit((c) => {
      delete c.plugins[props.plugin].connections[props.id];
      prune(c, at(props.plugin, "connections"));
    });
  };
  return (
    <div class="pad">
      <HttpConnectionFields
        bind={bind}
        mcp={mcp()}
        secret={{ value: () => newConnKeys[props.id], set: (val) => setNewConnKeys((k) => void put(k, props.id, val)) }}
        badge={<SecretBadge id={props.id} />}
      />
      <Show when={mcp()}>
        <McpList plugin={props.plugin} id={props.id} guard={props.guard} />
      </Show>
      <div class="bar end">
        <button class="ghost danger" onClick={remove}>
          Удалить подключение…
        </button>
      </div>
    </div>
  );
}

const PLACEHOLDER_HINT =
  "{параметр} в пути, запросе и заголовках заменяется значением аргумента; в пути и запросе оно кодируется для URL, " +
  "так что «/» или «?» в аргументе не меняют адрес. В теле строка, состоящая ровно из \"{параметр}\", становится " +
  "JSON-значением аргумента (число остаётся числом), а внутри текста — частью строки. Пустой необязательный " +
  "аргумент убирает пару запроса, заголовок или поле тела. Результат — JSON-указатель вроде /rates/{to}; без него " +
  "модель получает всё тело, обрезанное до 4000 знаков.";

/** Asks, then deletes a user tool and takes it out of every skill; true when deleted. */
export async function removeTool(plugin, name) {
  const yes = await ask({ title: `Удалить инструмент «${name}»?`, text: "Навыки перестанут его предлагать.", action: "Удалить" });
  if (!yes) return false;
  edit((c) => {
    delete c.plugins[plugin].tools[name];
    prune(c, at(plugin, "tools"));
    for (const p of Object.values(c.plugins ?? {}))
      for (const s of Object.values(p.skills ?? {})) {
        if (s.tools) s.tools = s.tools.filter((t) => t !== name);
        if (s.pinned) delete s.pinned[name];
        if (s.pinned && !Object.keys(s.pinned).length) delete s.pinned;
      }
  });
  return true;
}

/** An `ha_script` tool: its parameters come from the script's fields in HA. */
export function ScriptToolEditor(props) {
  const path = (...k) => at(props.plugin, "tools", props.name, ...k);
  const v = (...k) => getPath(cfg, path(...k));
  const set = (...k) => (value) => edit((c) => setPath(c, path(...k), value));
  return (
    <div class="pad">
      <div class="grid">
        <Area label="Описание для модели" rows={3} value={v("description")} onValue={set("description")} />
        <Json class="wide" label="Параметры (из полей скрипта)" rows={6} value={v("parameters")} onValue={set("parameters")} />
        <Text label="Скрипт" value={`script.${v("implementation", "script")}`} readOnly onValue={() => {}} />
        <Check
          label="Ждать ответ скрипта"
          value={!!v("implementation", "response")}
          onValue={(on) => set("implementation", "response")(on || undefined)}
        />
      </div>
      <More>
        Без ответа скрипт запускается через script.turn_on и работает дальше сам, а модель сразу узнаёт, что он
        запущен. С ответом stationd ждёт конца скрипта (не дольше таймаута инструмента) и отдаёт модели то, что скрипт
        вернул через stop с response_variable. Повторный импорт обновит параметры, а описание — только если вы его не
        меняли.
      </More>
      <FillerPick bind={cfgBind(at(props.plugin, "tools", props.name))} />
    </div>
  );
}

/** The filler said while the tool runs; unset, it follows from the kind of tool. */
export function FillerPick(props) {
  return (
    <div class="grid">
      <Pick
        label="Фраза, пока работает"
        empty="по виду инструмента"
        options={[...FILLER_CATEGORIES, "none"]}
        labels={FILLER_LABELS}
        value={props.bind.v("filler")}
        onValue={props.bind.set("filler")}
      />
    </div>
  );
}

/** A monospace editor with line numbers; `errorLine` is marked in the gutter. */
export function CodeArea(props) {
  let gutter;
  let layer;
  const numbers = () => Array.from({ length: Math.max(1, (props.value ?? "").split("\n").length) }, (_, i) => i + 1);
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
            readOnly={props.readOnly}
            onInput={(e) => props.onValue?.(e.currentTarget.value)}
            onScroll={(e) => {
              gutter.scrollTop = layer.scrollTop = e.currentTarget.scrollTop;
              layer.scrollLeft = e.currentTarget.scrollLeft;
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

/** Fields of a `rhai` tool: a script that reaches only the connections it uses. */
export function RhaiToolFields(props) {
  const { v, set } = props.bind;
  const [problem, setProblem] = createSignal(null);
  let timer;
  const compile = (script) => {
    clearTimeout(timer);
    timer = setTimeout(async () => {
      try {
        setProblem(await (await api("/api/rhai/check", { script })).json());
      } catch {
        setProblem(null);
      }
    }, 400);
  };
  const setScript = (script) => {
    set("implementation", "script")(script);
    compile(script);
  };
  compile(v("implementation", "script") ?? "");
  const builtinReach = ["open_meteo", "rss", "radio"];
  const reachable = () => [
    ...httpConnections().map((c) => c.id),
    ...all(cfg, "connections")
      .filter((c) => builtinReach.includes(c.id) && c.configured)
      .map((c) => c.id),
    ...(all(cfg, "connections").some((c) => c.id === "home_assistant") ? ["home_assistant"] : []),
    "device",
  ];
  const uses = () => v("uses") ?? [];
  const toggleUse = (id, on) => {
    const rest = uses().filter((u) => u !== id);
    set("uses")(on ? [...rest, id] : rest.length ? rest : undefined);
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
          value={v("description")}
          error={props.descriptionError}
          onValue={set("description")}
        />
        <ParamsEditor value={v("parameters")} onValue={set("parameters")} />
        <Num
          label="Таймаут, мс"
          placeholder="как у всех инструментов"
          value={v("implementation", "timeout_ms")}
          onValue={set("implementation", "timeout_ms")}
        />
      </div>
      <p class="hint">Подключения, к которым скрипт может обращаться (остальные ему недоступны):</p>
      <div class="chips">
        <For each={reachable()}>
          {(id) => <Check label={connectionTitle(cfg, id)} value={uses().includes(id)} onValue={(on) => toggleUse(id, on)} />}
        </For>
      </div>
      <CodeArea
        label="Скрипт Rhai"
        value={v("implementation", "script")}
        onValue={setScript}
        error={problem()?.error}
        errorLine={problem()?.line}
      />
      <More label="Что доступно скрипту">
        <p>{HOST_API}</p>
        <p>
          Скрипт работает в песочнице: не больше миллиона операций и таймаута инструмента, строки до 64 КБ, массивы до
          4096, карты до 1024 элементов, 32 вызова внешних функций; eval, модули и файлы недоступны. Секреты
          подключений скрипт не видит: stationd добавляет их сам.
        </p>
      </More>
    </>
  );
}

/** Fields of an `http` tool: a request template to one http connection. */
export function HttpToolFields(props) {
  const { v, set } = props.bind;
  const impl = (k) => v("implementation", k);
  const setImpl = (k) => set("implementation", k);
  return (
    <>
      <div class="grid">
        <Area
          label="Описание для модели"
          rows={3}
          placeholder="Что делает инструмент и когда его вызывать"
          value={v("description")}
          error={props.descriptionError}
          onValue={set("description")}
        />
        <ParamsEditor value={v("parameters")} onValue={set("parameters")} />
        <Pick
          label="Подключение"
          options={httpConnections().map((c) => c.id)}
          value={v("uses")?.[0]}
          onValue={(id) => set("uses")([id])}
        />
        <Pick label="Метод" options={METHODS} value={impl("method") ?? "GET"} onValue={setImpl("method")} />
        <Text label="Путь или адрес" placeholder="/v6/latest/{base}" value={impl("url")} onValue={setImpl("url")} />
        <Pairs
          label="Параметры запроса"
          what="имя = значение"
          rows={2}
          placeholder="symbols = {to}"
          value={impl("query")}
          onValue={setImpl("query")}
        />
        <Pairs
          label="Заголовки"
          what="заголовок = значение"
          rows={2}
          placeholder="Accept-Language = ru"
          value={impl("headers")}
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
        <Text label="Результат (JSON-указатель)" placeholder="/rates/{to}" value={impl("result")} onValue={setImpl("result")} />
        <Num label="Таймаут, мс" placeholder="как у всех инструментов" value={impl("timeout_ms")} onValue={setImpl("timeout_ms")} />
        <Num label="Предел ответа, байт" placeholder="262144" value={impl("max_bytes")} onValue={setImpl("max_bytes")} />
      </div>
      <More label="Как подставляются параметры">{PLACEHOLDER_HINT}</More>
    </>
  );
}

/** The tools an MCP server lists, fetched now with the edited connection. */
function McpList(props) {
  const tools = () => all(cfg, "tools").filter((t) => t.kind === "mcp" && t.uses[0] === props.id);
  const [busy, setBusy] = createSignal(false);
  const refresh = () =>
    props.guard(async () => {
      setBusy(true);
      try {
        const resp = await api("/api/mcp/tools", {
          config: snapshot(cfg),
          connection: props.id,
          key: newConnKeys[props.id],
        });
        setMcpList(props.id, (await resp.json()).tools);
      } finally {
        setBusy(false);
      }
    });
  return (
    <div class="tryout">
      <div class="bar">
        <span class="hint grow">
          Инструменты сервера: {tools().filter((t) => !t.missing).length || "нет"}. Добавляйте их в навыки, проверить —{" "}
          в <a href="#skills/tools">инструментах</a>.
        </span>
        <button disabled={busy()} onClick={refresh}>
          {busy() ? "Запрашиваю…" : "Обновить список"}
        </button>
      </div>
      <For each={tools()}>{(t) => <McpToolInfo tool={t} />}</For>
    </div>
  );
}

export function McpToolInfo(props) {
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
export function McpTryOut(props) {
  return <TryOut name={props.tool.name} params={props.tool.params} conn={props.tool.uses[0]} guard={props.guard} />;
}

/** One real run of a tool; `config` (a function) stands for the edited config, as in a dialog. */
export function TryOut(props) {
  const params = () =>
    props.params ?? Object.keys(getPath(cfg, at(props.plugin, "tools", props.name, "parameters", "properties")) ?? {});
  const [args, setArgs] = createSignal("");
  const [out, setOut] = createSignal(null);
  const [busy, setBusy] = createSignal(false);
  const run = async () => {
    let parsed;
    try {
      parsed = JSON.parse(args().trim() || "{}");
    } catch {
      return setOut({ error: "Тестовые аргументы — не JSON" });
    }
    const conn = props.conn ?? getPath(cfg, at(props.plugin, "tools", props.name, "uses"))?.[0];
    setBusy(true);
    try {
      const resp = await api("/api/tools/test", {
        config: props.config?.() ?? snapshot(cfg),
        tool: props.name,
        arguments: parsed,
        key: props.secret ?? newConnKeys[conn],
      });
      setOut(await resp.json());
    } catch (e) {
      if (e instanceof AuthError) props.guard(() => Promise.reject(e));
      else setOut({ error: e.message });
    } finally {
      setBusy(false);
    }
  };
  const shown = (v) => (typeof v === "string" ? v : JSON.stringify(v, null, 2));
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
        <button type="button" class="primary" disabled={busy() || props.disabled} onClick={run}>
          {busy() ? "Проверяю…" : "Проверить"}
        </button>
      </div>
      <Show when={out()}>
        <dl class="facts" aria-live="polite">
          <Show when={out().request}>
            <div>
              <dt>Запрос</dt>
              <dd>
                <pre class="raw">
                  {[
                    `${out().request.method} ${out().request.url ?? out().request.name}`,
                    ...Object.entries(out().request.headers ?? {}).map(([k, v]) => `${k}: ${v}`),
                    ...(out().request.body === undefined ? [] : ["", shown(out().request.body)]),
                    ...(out().request.arguments === undefined ? [] : ["", shown(out().request.arguments)]),
                  ].join("\n")}
                </pre>
              </dd>
            </div>
          </Show>
          <Show when={out().status}>
            <div>
              <dt>Статус</dt>
              <dd>{out().status}</dd>
            </div>
          </Show>
          <Show when={out().elapsed_ms !== undefined}>
            <div>
              <dt>Время</dt>
              <dd>{out().elapsed_ms} мс</dd>
            </div>
          </Show>
          <Show when={out().logs?.length}>
            <div>
              <dt>Журнал скрипта</dt>
              <dd>
                <pre class="raw">{out().logs.join("\n")}</pre>
              </dd>
            </div>
          </Show>
          <div>
            <dt>{out().error ? "Ошибка" : "Модель получит"}</dt>
            <dd>
              <Show when={out().error} fallback={<pre class="raw">{shown(out().result)}</pre>}>
                <span class="bad">{out().error}</span>
              </Show>
            </dd>
          </div>
        </dl>
      </Show>
    </div>
  );
}

const firstLine = (text) => (text ?? "").split("\n")[0];

/** Tools to choose for a skill: a search, groups by plugin, and the connections each tool needs. */
export function ToolPicker(props) {
  const [query, setQuery] = createSignal("");
  const fits = (t) => {
    const q = query().trim().toLowerCase();
    return !q || [t.name, t.title, t.description].some((x) => x?.toLowerCase().includes(q));
  };
  const groups = () =>
    plugins(cfg)
      .map((p) => ({
        id: p.id,
        title: p.title,
        tools: p.tools.filter((t) => (!t.missing || props.value.includes(t.name)) && fits(t)),
      }))
      .filter((g) => g.tools.length);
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

const tryJson = (raw) => {
  try {
    return JSON.parse(raw);
  } catch {
    return raw;
  }
};

const KIND_NAMES = { http: "запрос", rhai: "скрипт", mcp: "MCP", ha_script: "скрипт Home Assistant" };

/** How a tool works, in a few words: its kind and the connections it reaches. */
export function toolKind(t) {
  const kind = t.builtin ? "встроенный" : (KIND_NAMES[t.kind] ?? t.kind ?? "");
  const conns = t.kind === "ha_script" ? [] : t.uses.filter((u) => u !== "device").map((u) => connectionTitle(cfg, u));
  return [kind, conns.join(", ")].filter(Boolean).join(" · ");
}

/** Whether tool `name` can run now, as `{dot, text, error}`; `dot` is a `.dot` class. */
export function toolState(name) {
  if (!all(cfg, "tools").some((t) => t.name === name)) return { dot: "bad", text: "нет такого инструмента" };
  const why = missing(cfg, name);
  if (why) return { dot: "bad", text: why };
  const blocked = blockers(cfg, name);
  if (blocked.length)
    return {
      dot: "bad",
      text: blocked.map((c) => `${connectionTitle(cfg, c)}: ${CONNECTION_STATES[connectionState(cfg, c)]}`).join(", "),
      error: blocked.map((c) => health()[c]?.error).filter(Boolean).join("; "),
    };
  return { dot: "ok", text: "работает" };
}

export function StateText(props) {
  return (
    <span class={["state", { bad: props.s.dot === "bad", off: props.s.dot === "off" }]} title={props.s.error ?? ""}>
      <span class={["dot", props.s.dot]} />
      {props.s.text}
    </span>
  );
}

/** What a skill is for: when it is needed, example phrases, its prompt. */
export function SkillAbout(props) {
  const { v, set } = props.bind;
  // Read once: closing the fold while the prompt is being cleared would lose the caret.
  const hadPrompt = !!v("prompt");
  return (
    <>
      <Area
        label="Когда нужен"
        rows={3}
        placeholder="Курсы валют и пересчёт сумм между валютами"
        value={v("description")}
        onValue={set("description")}
      />
      <ListEditor label="Примеры фраз" add="Фраза" placeholder="Почём доллар?" value={v("examples")} onValue={set("examples")} />
      <Show when={(v("tools") ?? []).includes("ha_call")}>
        <Lines
          label="Домены Home Assistant для ha_call"
          rows={2}
          placeholder="climate"
          value={v("ha_domains")}
          onValue={set("ha_domains")}
        />
      </Show>
      <details class="sub" open={hadPrompt}>
        <summary>Подсказка модели</summary>
        <Area
          label="Добавляется в системный промпт, пока навык включён"
          rows={3}
          value={v("prompt")}
          onValue={set("prompt")}
        />
      </details>
    </>
  );
}

const X = () => (
  <svg class="icon" viewBox="0 0 24 24" aria-hidden="true">
    <path d="M6 6l12 12M18 6L6 18" />
  </svg>
);

/**
 * The tools a skill gives the model: state, pinned parameters, an inline picker.
 * `tools` with `readOnly` shows a built-in skill's list; `skill` is left out of «ещё в».
 */
export function SkillTools(props) {
  const chosen = () => props.tools ?? props.bind.v("tools") ?? [];
  const [picking, setPicking] = createSignal(!!props.open);
  const toolInfo = (name) => all(cfg, "tools").find((t) => t.name === name);
  const toggleTool = (name, on) =>
    props.bind.mut((s) => {
      const tools = (s.tools ?? []).filter((t) => t !== name);
      if (on) tools.push(name);
      put(s, "tools", tools.length ? tools : undefined);
      if (!on && s.pinned) {
        delete s.pinned[name];
        prune(s, "pinned");
      }
    });
  const others = (name) =>
    skillsUsing(cfg, name)
      .filter((s) => s.id !== props.skill)
      .map((s) => s.title);
  const schemaType = (tool, param) =>
    toolInfo(tool)?.parameters?.properties?.[param]?.type ??
    getPath(cfg, at(toolInfo(tool)?.plugin ?? "", "tools", tool, "parameters", "properties", param, "type"));
  const pins = (tool) =>
    Object.fromEntries(
      Object.entries(props.bind?.v("pinned", tool) ?? {}).map(([k, val]) => [k, typeof val === "string" ? val : JSON.stringify(val)]),
    );
  const setPins = (tool) => (map) =>
    props.bind.mut((s) => {
      const typed = Object.entries(map ?? {}).map(([k, raw]) => [k, schemaType(tool, k) === "string" ? raw : tryJson(raw)]);
      setPath(s, `pinned.${tool}`, typed.length ? Object.fromEntries(typed) : undefined);
      prune(s, "pinned");
    });
  const pinLine = (tool) =>
    Object.entries(pins(tool))
      .map(([k, val]) => `${k} = ${val}`)
      .join(", ");
  const about = (name) =>
    [toolInfo(name) && toolKind(toolInfo(name)), others(name).length && `ещё в «${others(name).join("», «")}»`]
      .filter(Boolean)
      .join(" · ");
  return (
    <div class="gives">
      <For each={chosen()} fallback={<p class="empty">Без инструментов навык — только подсказка модели.</p>}>
        {(name) => (
          <div class="li">
            <div class="grow">
              <Show when={toolInfo(name)} fallback={<code class="tname">{name}</code>}>
                <a href={href("skills", "tool", toolInfo(name).plugin, name)}>
                  <code class="tname">{name}</code>
                </a>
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
                    placeholder={(toolInfo(name)?.params ?? []).map((p) => `${p} = …`).join("\n") || "параметр = значение"}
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
            Закреплённый параметр модель не видит: stationd подставляет его сам. Если один инструмент закреплён в
            нескольких включённых навыках по-разному, модель получает его отдельно для каждого навыка под именем
            «инструмент__навык».
          </More>
        </div>
      </Show>
    </div>
  );
}

/** Everything of a skill but its title and id, for the «Новый навык» dialog. */
export function SkillFields(props) {
  return (
    <>
      <SkillAbout bind={props.bind} />
      <SkillTools bind={props.bind} open />
    </>
  );
}
