import { createSignal, For, Show, snapshot } from "solid-js";
import { api } from "./api.js";
import { Area, Check, Json, Lines, Num, Pairs, Pick, Text } from "./fields.jsx";
import { all, setMcpList } from "./model.js";
import { cfg, connKeys, edit, getPath, newConnKeys, prune, put, setNewConnKeys, setPath } from "./state.js";

const METHODS = ["GET", "POST", "PUT", "PATCH", "DELETE"];
const ID = /^[a-z0-9_]+$/;

const at = (...parts) => ["plugins", ...parts].join(".");

/** Asks for a new id; null when cancelled or malformed. */
export function askId(what) {
  const id = prompt(`${what} — латинские строчные буквы, цифры и _`)?.trim();
  if (!id) return null;
  if (!ID.test(id) || id.includes("__")) {
    alert(`«${id}» не подходит: только a–z, 0–9 и одиночные _`);
    return null;
  }
  return id;
}

const httpConnections = () => all(cfg, "connections").filter((c) => c.type === "http");

export function newPlugin() {
  const id = askId("Id плагина");
  if (!id) return;
  if (cfg.plugins?.[id] || all(cfg, "skills").some((s) => s.plugin === id)) return alert(`Плагин ${id} уже есть`);
  const title = prompt("Название плагина", id)?.trim();
  if (!title) return;
  edit((c) => setPath(c, at(id), { title }));
}

export function addConnection(plugin, type = "http") {
  const id = askId(type === "mcp" ? "Id MCP-сервера (станет началом имён его инструментов)" : "Id подключения");
  if (!id) return;
  if (all(cfg, "connections").some((c) => c.id === id)) return alert(`Подключение ${id} уже есть`);
  edit((c) => setPath(c, at(plugin, "connections", id), { type, base_url: "https://" }));
  location.hash = "#connections";
}

const RHAI_TEMPLATE = `// args — аргументы от модели. Что скрипт вернёт (строку или карту), получит модель.
let t = now();
\`Сейчас \${t.time}\`
`;

export function addTool(plugin, kind = "http") {
  if (kind === "rhai") return addRhaiTool(plugin);
  const conns = httpConnections();
  if (!conns.length) return alert("Сначала добавьте подключение HTTP: инструмент обращается только к нему.");
  const name = askId("Имя инструмента");
  if (!name) return;
  if (all(cfg, "tools").some((t) => t.name === name)) return alert(`Инструмент ${name} уже есть`);
  const own = conns.find((c) => c.plugin === plugin) ?? conns[0];
  edit((c) =>
    setPath(c, at(plugin, "tools", name), {
      description: "",
      uses: [own.id],
      parameters: { type: "object", properties: {} },
      implementation: { kind: "http", method: "GET", url: "/" },
    }),
  );
  location.hash = "#tools";
}

function addRhaiTool(plugin) {
  const name = askId("Имя инструмента");
  if (!name) return;
  if (all(cfg, "tools").some((t) => t.name === name)) return alert(`Инструмент ${name} уже есть`);
  edit((c) =>
    setPath(c, at(plugin, "tools", name), {
      description: "",
      parameters: { type: "object", properties: {} },
      implementation: { kind: "rhai", script: RHAI_TEMPLATE },
    }),
  );
  location.hash = "#tools";
}

/** Whether stationd lets this page change scripts: over HTTPS or from the speaker itself. */
export const scriptsEditable = () =>
  location.protocol === "https:" || ["localhost", "127.0.0.1", "[::1]"].includes(location.hostname);

export function addSkill(plugin) {
  const id = askId("Id навыка");
  if (!id) return;
  if (all(cfg, "skills").some((s) => s.id === id)) return alert(`Навык ${id} уже есть`);
  edit((c) => setPath(c, at(plugin, "skills", id), { title: id }));
}

function SecretBadge(props) {
  const state = () => (newConnKeys[props.id] ? ["warn", "будет заменён"] : connKeys[props.id] ? ["ok", "задан"] : ["bad", "не задан"]);
  return <span class={["badge", state()[0]]}>секрет {state()[1]}</span>;
}

export function HttpConnectionEditor(props) {
  const path = (k) => at(props.plugin, "connections", props.id, k);
  const v = (k) => getPath(cfg, path(k));
  const set = (k) => (value) => edit((c) => setPath(c, path(k), value));
  const host = () => {
    try {
      return new URL(v("base_url")).hostname;
    } catch {
      return "";
    }
  };
  const mcp = () => v("type") === "mcp";
  const remove = () => {
    if (!confirm(`Удалить подключение «${props.id}»? Его инструменты перестанут проходить проверку.`)) return;
    setNewConnKeys((k) => void delete k[props.id]);
    edit((c) => {
      delete c.plugins[props.plugin].connections[props.id];
      prune(c, at(props.plugin, "connections"));
    });
  };
  return (
    <div class="pad">
      <div class="grid">
        <Text
          class="wide"
          label={mcp() ? "Адрес MCP-сервера" : "Базовый адрес"}
          placeholder={mcp() ? "http://homeassistant.local:8123/api/mcp" : "https://api.example.com/v1"}
          value={v("base_url")}
          onValue={set("base_url")}
        />
        <Lines
          label="Разрешённые хосты"
          rows={2}
          placeholder={host() || "api.example.com"}
          value={v("allowed_hosts")}
          onValue={set("allowed_hosts")}
        />
        <Show when={!mcp()}>
          <Text label="Путь проверки" placeholder="/health" value={v("health_path")} onValue={set("health_path")} />
        </Show>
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
        <Show when={v("auth")}>
          <Text label="Заголовок" placeholder="Authorization" value={v("auth")?.header} onValue={set("auth.header")} />
          <Text label="Схема" placeholder="Bearer" value={v("auth")?.scheme} onValue={set("auth.scheme")} />
          <Text
            type="password"
            label="Новый секрет"
            placeholder="не менять"
            value={newConnKeys[props.id]}
            onValue={(val) => setNewConnKeys((k) => void put(k, props.id, val.trim()))}
          />
          <div>
            <SecretBadge id={props.id} />
          </div>
        </Show>
      </div>
      <Show when={mcp()}>
        <p class="hint">
          stationd говорит с сервером по MCP Streamable HTTP: сначала ревизией 2026-07-28, а со старым сервером — через
          initialize и сессию. Подключение на связи, пока сервер отдаёт список инструментов; список обновляется раз в
          минуту и по уведомлению сервера. Описания инструментов пишет сервер: модель получает их с пометкой, что это
          слова внешнего сервера, не длиннее 600 знаков. Для Home Assistant: адрес …/api/mcp, авторизация Bearer,
          секрет — долгоживущий токен. Хосты и домашняя сеть — как у HTTP-подключений; секрет хранится на колонке и
          не попадает в экспорт.
        </p>
        <McpList plugin={props.plugin} id={props.id} guard={props.guard} />
      </Show>
      <p class="hint" hidden={mcp()}>
        Хосты — те, к которым инструменты могут обращаться; пусто — только хост базового адреса. Путь проверки должен
        отвечать 2xx; без него подключение на связи, если базовый адрес отвечает на HEAD без ошибки 5xx. Домашнюю сеть
        (192.168.*, 10.*, localhost и подобные) разрешайте только для своего сервера. Секрет хранится в файле на
        колонке, сюда не возвращается и не попадает в экспорт плагина; схема «Bearer» даёт заголовок «Bearer секрет»,
        пустая схема — один секрет.
      </p>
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

function removeTool(plugin, name) {
  if (!confirm(`Удалить инструмент «${name}»? Навыки перестанут его предлагать.`)) return;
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
      <p class="hint">
        Без ответа скрипт запускается через script.turn_on и работает дальше сам, а модель сразу узнаёт, что он
        запущен. С ответом stationd ждёт конца скрипта (не дольше таймаута инструмента) и отдаёт модели то, что скрипт
        вернул через stop с response_variable. Повторный импорт обновит параметры, а описание — только если вы его не
        меняли.
      </p>
      <div class="bar end">
        <button class="ghost danger" onClick={() => removeTool(props.plugin, props.name)}>
          Удалить инструмент…
        </button>
      </div>
    </div>
  );
}

/** A monospace editor with line numbers; `errorLine` is marked in the gutter. */
export function CodeArea(props) {
  let gutter;
  const numbers = () => Array.from({ length: Math.max(1, (props.value ?? "").split("\n").length) }, (_, i) => i + 1);
  return (
    <div class={["f", "wide", props.class]}>
      <span>{props.label}</span>
      <div class="code">
        <pre class="gutter" ref={gutter} aria-hidden="true">
          <For each={numbers()}>{(n) => <span class={{ bad: n === props.errorLine }}>{n}</span>}</For>
        </pre>
        <textarea
          aria-label={props.label}
          spellcheck={false}
          wrap="off"
          rows={props.rows ?? 14}
          value={props.value ?? ""}
          readOnly={props.readOnly}
          onInput={(e) => props.onValue?.(e.currentTarget.value)}
          onScroll={(e) => (gutter.scrollTop = e.currentTarget.scrollTop)}
        />
      </div>
      <Show when={props.error}>
        <em class="bad">{props.error}</em>
      </Show>
    </div>
  );
}

const HOST_API =
  "args — аргументы; http(подключение, метод, путь, #{запрос}, тело или ()) → #{status, body}; " +
  "ha_state(entity) → #{state, attributes}; ha_call(домен, сервис, entity или [entity], #{данные} или ()); " +
  "set_volume(0..10); set_timer(секунды, подпись); log(текст); now() → #{unix, date, time, hour, minute, weekday}.";

/** A `rhai` tool: a script that reaches only the connections it uses. */
export function RhaiToolEditor(props) {
  const path = (...k) => at(props.plugin, "tools", props.name, ...k);
  const v = (...k) => getPath(cfg, path(...k));
  const set = (...k) => (value) => edit((c) => setPath(c, path(...k), value));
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
  const reachable = () => [
    ...httpConnections().map((c) => c.id),
    ...(all(cfg, "connections").some((c) => c.id === "home_assistant") ? ["home_assistant"] : []),
    "device",
  ];
  const uses = () => v("uses") ?? [];
  const toggleUse = (id, on) => {
    const rest = uses().filter((u) => u !== id);
    set("uses")(on ? [...rest, id] : rest.length ? rest : undefined);
  };
  return (
    <div class="pad">
      <Show when={!scriptsEditable()}>
        <p class="badge warn">
          Панель открыта без HTTPS: stationd не сохранит новый или изменённый скрипт и не запустит проверку. Откройте
          панель по https:// или через ssh -L с колонки.
        </p>
      </Show>
      <div class="grid">
        <Area label="Описание для модели" rows={3} value={v("description")} onValue={set("description")} />
        <Json class="wide" label="Параметры (JSON Schema)" rows={5} value={v("parameters")} onValue={set("parameters")} />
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
          {(id) => <Check label={id} value={uses().includes(id)} onValue={(on) => toggleUse(id, on)} />}
        </For>
      </div>
      <CodeArea
        label="Скрипт Rhai"
        value={v("implementation", "script")}
        onValue={setScript}
        error={problem()?.error}
        errorLine={problem()?.line}
      />
      <p class="hint">{HOST_API}</p>
      <p class="hint">
        Скрипт работает в песочнице: не больше миллиона операций и таймаута инструмента, строки до 64 КБ, массивы до
        4096, карты до 1024 элементов, 32 вызова внешних функций; eval, модули и файлы недоступны. Секреты
        подключений скрипт не видит: stationd добавляет их сам.
      </p>
      <TryOut plugin={props.plugin} name={props.name} guard={props.guard} rhai />
      <div class="bar end">
        <button class="ghost danger" onClick={() => removeTool(props.plugin, props.name)}>
          Удалить инструмент…
        </button>
      </div>
    </div>
  );
}

export function HttpToolEditor(props) {
  const path = (...k) => at(props.plugin, "tools", props.name, ...k);
  const v = (...k) => getPath(cfg, path(...k));
  const set = (...k) => (value) => edit((c) => setPath(c, path(...k), value));
  const impl = (k) => v("implementation", k);
  const setImpl = (k) => set("implementation", k);
  const remove = () => removeTool(props.plugin, props.name);
  return (
    <div class="pad">
      <div class="grid">
        <Area
          label="Описание для модели"
          rows={3}
          placeholder="Что делает инструмент и когда его вызывать"
          value={v("description")}
          onValue={set("description")}
        />
        <Json
          class="wide"
          label="Параметры (JSON Schema)"
          rows={6}
          placeholder={'{"type": "object", "required": ["city"], "properties": {"city": {"type": "string", "description": "Город"}}}'}
          value={v("parameters")}
          onValue={set("parameters")}
        />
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
      <p class="hint">{PLACEHOLDER_HINT}</p>
      <TryOut plugin={props.plugin} name={props.name} guard={props.guard} />
      <div class="bar end">
        <button class="ghost danger" onClick={remove}>
          Удалить инструмент…
        </button>
      </div>
    </div>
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
          Инструменты сервера: {tools().filter((t) => !t.missing).length || "нет"}. Добавляйте их в навыки на странице{" "}
          <a href="#skills">Навыки</a>; проверить можно на странице <a href="#tools">Инструменты</a>.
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

function TryOut(props) {
  const params = () =>
    props.params ?? Object.keys(getPath(cfg, at(props.plugin, "tools", props.name, "parameters", "properties")) ?? {});
  const [args, setArgs] = createSignal("");
  const [out, setOut] = createSignal(null);
  const [busy, setBusy] = createSignal(false);
  const run = () =>
    props.guard(async () => {
      let parsed;
      try {
        parsed = JSON.parse(args().trim() || "{}");
      } catch {
        throw new Error("Тестовые аргументы — не JSON");
      }
      const conn = props.conn ?? getPath(cfg, at(props.plugin, "tools", props.name, "uses"))?.[0];
      setBusy(true);
      try {
        const resp = await api("/api/tools/test", {
          config: snapshot(cfg),
          tool: props.name,
          arguments: parsed,
          key: newConnKeys[conn],
        });
        setOut(await resp.json());
      } finally {
        setBusy(false);
      }
    });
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
        <button class="primary" disabled={busy()} onClick={run}>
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

const tryJson = (raw) => {
  try {
    return JSON.parse(raw);
  } catch {
    return raw;
  }
};

export function SkillEditor(props) {
  const path = (...k) => at(props.plugin, "skills", props.id, ...k);
  const v = (...k) => getPath(cfg, path(...k));
  const set = (...k) => (value) => edit((c) => setPath(c, path(...k), value));
  const chosen = () => v("tools") ?? [];
  const toggleTool = (name, on) =>
    edit((c) => {
      const tools = chosen().filter((t) => t !== name);
      setPath(c, path("tools"), on ? [...tools, name] : tools.length ? tools : undefined);
      if (!on) {
        setPath(c, path("pinned", name), undefined);
        prune(c, path("pinned"));
      }
    });
  const toolInfo = (name) => all(cfg, "tools").find((t) => t.name === name);
  const schemaType = (tool, param) =>
    toolInfo(tool)?.parameters?.properties?.[param]?.type ??
    getPath(cfg, at(toolInfo(tool)?.plugin ?? "", "tools", tool, "parameters", "properties", param, "type"));
  const pins = (tool) =>
    Object.fromEntries(
      Object.entries(v("pinned", tool) ?? {}).map(([k, val]) => [k, typeof val === "string" ? val : JSON.stringify(val)]),
    );
  const setPins = (tool) => (map) =>
    edit((c) => {
      const typed = Object.entries(map ?? {}).map(([k, raw]) => [k, schemaType(tool, k) === "string" ? raw : tryJson(raw)]);
      setPath(c, path("pinned", tool), typed.length ? Object.fromEntries(typed) : undefined);
      prune(c, path("pinned"));
    });
  const remove = () => {
    if (!confirm(`Удалить навык «${v("title") ?? props.id}»?`)) return;
    edit((c) => {
      delete c.plugins[props.plugin].skills[props.id];
      prune(c, at(props.plugin, "skills"));
    });
  };
  return (
    <div>
      <div class="grid">
        <Text label="Название" value={v("title")} onValue={set("title")} />
        <Text class="wide" label="Описание" value={v("description")} onValue={set("description")} />
        <Lines label="Примеры фраз" rows={2} value={v("examples")} onValue={set("examples")} />
        <Area
          label="Подсказка модели"
          rows={3}
          placeholder="Добавляется в системный промпт, пока навык включён"
          value={v("prompt")}
          onValue={set("prompt")}
        />
      </div>
      <p class="hint">Инструменты навыка; без них навык — только подсказка модели.</p>
      <div class="chips">
        <For each={all(cfg, "tools").map((t) => t.name)}>
          {(name) => <Check label={name} value={chosen().includes(name)} onValue={(on) => toggleTool(name, on)} />}
        </For>
      </div>
      <For each={chosen()}>
        {(tool) => (
          <Pairs
            label={`Закреплённые параметры ${tool}`}
            what="параметр = значение"
            rows={2}
            placeholder={(toolInfo(tool)?.params ?? []).map((p) => `${p} = …`).join("\n") || "параметр = значение"}
            value={pins(tool)}
            onValue={setPins(tool)}
          />
        )}
      </For>
      <p class="hint">
        Закреплённый параметр модель не видит: stationd подставляет его сам. Если один инструмент закреплён в
        нескольких включённых навыках по-разному, модель получает его отдельно для каждого навыка под именем
        «инструмент__навык».
      </p>
      <div class="bar end">
        <button class="ghost danger" onClick={remove}>
          Удалить навык…
        </button>
      </div>
    </div>
  );
}
