import { createSignal, createStore, For, Show, onSettled, snapshot } from "solid-js";
import { api } from "./api.js";
import { StateBadge } from "./connections.jsx";
import { Actions, PluginChoice, createPluginChoice, focusFirst, loadScripts } from "./create.jsx";
import { ErrorText, Modal, TitleId, checkPlugin, createNamed, idProblem, merged, say, useAction } from "./dialog.jsx";
import { Pick, Text } from "./fields.jsx";
import {
  HttpToolEditor,
  HttpToolFields,
  McpToolInfo,
  McpTryOut,
  RHAI_TEMPLATE,
  RhaiToolEditor,
  RhaiToolFields,
  CodeArea,
  NO_TLS,
  ScriptToolEditor,
  TryOut,
  httpConnections,
  scriptsEditable,
  storeBind,
} from "./plugedit.jsx";
import {
  all,
  blockers,
  connectionState,
  connectionTitle,
  health,
  mcpLists,
  missing,
  setMcpList,
  skillsUsing,
} from "./model.js";
import { cfg, edit, getPath, newConnKeys, setPath } from "./state.js";

export function Tools(props) {
  const [offered, setOffered] = createSignal(null);
  const refresh = () =>
    props.guard(async () => {
      const data = await (await api("/api/tools")).json();
      setOffered(data.tools.map((t) => t.function));
      await props.refresh();
    });
  onSettled(() => {
    refresh();
  });
  const base = (name) => all(cfg, "tools").find((t) => t.name === name || name.startsWith(`${t.name}__`))?.name ?? name;
  const live = (name) => (offered() ?? []).find((t) => t.name === name || t.name.startsWith(`${name}__`));
  const names = () => all(cfg, "tools").map((t) => t.name);
  const missing = () => names().filter((n) => !live(n));
  const [adding, setAdding] = createSignal(false);

  return (
    <section>
      <div class="bar">
        <p class="hint grow">
          Функции, которые модель видит сейчас, с описаниями ровно в том виде, в каком она их получает. Инструмент
          предлагается, пока он есть во включённом навыке и все его подключения на связи. Список берётся у
          запущенного stationd, поэтому несохранённые правки в нём ещё не видны.
        </p>
        <button onClick={refresh}>Обновить</button>
        <button class="primary" onClick={() => setAdding(true)}>
          Добавить инструмент
        </button>
      </div>
      <Show when={adding()}>
        <ToolDialog guard={props.guard} onClose={() => setAdding(false)} />
      </Show>
      <Show when={offered()} fallback={<p class="hint">Загрузка…</p>}>
        <For each={offered()}>
          {(t) => (
            <Tool
              name={t.name}
              description={t.description}
              parameters={t.parameters}
              guard={props.guard}
              editor={live(base(t.name))?.name === t.name}
            />
          )}
        </For>
        <Show when={missing().length}>
          <h3>Сейчас не предлагаются</h3>
          <p class="hint">Ни один включённый навык их не использует, либо подключение не настроено или недоступно.</p>
          <For each={missing()}>{(n) => <Tool name={n} off guard={props.guard} editor />}</For>
        </Show>
      </Show>
    </section>
  );
}

function Tool(props) {
  // An offered name may be derived, `tool__skill`, for a tool a skill pins.
  const tool = () => all(cfg, "tools").find((t) => t.name === props.name || props.name.startsWith(`${t.name}__`));
  const skills = () => skillsUsing(cfg, tool()?.name ?? props.name);
  const why = () => {
    if (!props.off) return "";
    if (missing(cfg, props.name)) return missing(cfg, props.name);
    const blocked = blockers(cfg, tool()?.name ?? props.name);
    if (blocked.length) return `подключение: ${blocked.map((c) => connectionTitle(cfg, c)).join(", ")}`;
    return skills().some((s) => s.enabled) ? "" : "навык выключен";
  };
  const description = () => props.description ?? tool()?.description ?? "";
  const lines = () => description().split("\n");
  return (
    <div class={["row", "tool", { off: props.off }]}>
      <div class="about">
        <code class="name">{props.name}</code>
        <Show when={description()}>
          <span>{lines()[0]}</span>
        </Show>
        <Show when={lines().length > 1}>
          <details>
            <summary class="hint">Полное описание</summary>
            <pre class="raw">{description()}</pre>
          </details>
        </Show>
        <Show when={why()}>
          <span class="badge warn">{why()}</span>
        </Show>
      </div>
      <div class="about">
        <span class="hint">
          Навыки: <a href="#skills">{skills().map((s) => s.title).join(", ") || "—"}</a>
        </span>
        <span class="hint">
          Подключения:{" "}
          <For each={tool()?.uses ?? []} fallback="—">
            {(c, i) => (
              <>
                {i() ? ", " : ""}
                <a href="#connections">{connectionTitle(cfg, c)}</a>{" "}
                <StateBadge state={connectionState(cfg, c)} error={health()[c]?.error} />
              </>
            )}
          </For>
        </span>
      </div>
      <Show when={tool()?.kind === "http" && props.editor}>
        <details class="wide">
          <summary>Изменить и проверить</summary>
          <HttpToolEditor plugin={tool().plugin} name={tool().name} guard={props.guard} />
        </details>
      </Show>
      <Show when={tool()?.kind === "mcp" && !tool().missing && props.editor}>
        <details class="wide">
          <summary>Схема и проверка</summary>
          <McpToolInfo tool={tool()} />
          <McpTryOut tool={tool()} guard={props.guard} />
        </details>
      </Show>
      <Show when={tool()?.kind === "rhai" && props.editor}>
        <details class="wide">
          <summary>Скрипт и проверка</summary>
          <RhaiToolEditor plugin={tool().plugin} name={tool().name} guard={props.guard} />
        </details>
      </Show>
      <Show when={tool()?.builtin && tool().script && props.editor}>
        <details class="wide">
          <summary>Скрипт</summary>
          <BuiltinScript tool={tool()} description={description()} parameters={props.parameters} guard={props.guard} />
        </details>
      </Show>
      <Show when={tool()?.kind === "ha_script" && props.editor}>
        <details class="wide">
          <summary>Изменить</summary>
          <ScriptToolEditor plugin={tool().plugin} name={tool().name} />
        </details>
      </Show>
    </div>
  );
}

/** A built-in tool's script, read-only, with a way to start a tool of one's own from it. */
function BuiltinScript(props) {
  const [copying, setCopying] = createSignal(false);
  return (
    <div class="pad">
      <CodeArea label="Скрипт Rhai (встроенный, только чтение)" value={props.tool.script} readOnly />
      <div class="bar">
        <p class="hint grow">
          Встроенный инструмент делает ровно это. Копия в своём пакете работает так же и правится как любой скрипт Rhai;
          встроенный при этом не меняется.
        </p>
        <button onClick={() => setCopying(true)} disabled={!scriptsEditable()}>
          Скопировать в свой пакет
        </button>
      </div>
      <Show when={!scriptsEditable()}>
        <p class="alert warn">{NO_TLS}</p>
      </Show>
      <Show when={copying()}>
        <CopyDialog {...props} onClose={() => setCopying(false)} />
      </Show>
    </div>
  );
}

function CopyDialog(props) {
  let box;
  focusFirst(() => box);
  const [name, setName] = createSignal(`my_${props.tool.name}`);
  const choice = createPluginChoice();
  const [tried, setTried] = createSignal(false);
  const act = useAction(props.guard);
  const nameError = () => idProblem(name(), all(cfg, "tools").map((t) => t.name));
  const apply = (c) => {
    choice.apply(c);
    setPath(c, `plugins.${choice.id()}.tools.${name()}`, {
      description: props.description || `Копия встроенного ${props.tool.name}.`,
      parameters: structuredClone(props.parameters ?? { type: "object", properties: {} }),
      uses: [...props.tool.uses],
      implementation: { kind: "rhai", script: props.tool.script },
    });
  };
  const add = (e) => {
    e.preventDefault();
    setTried(true);
    if (nameError() || choice.problem()) return;
    act.run(async () => {
      await checkPlugin(apply, choice.id());
      edit(apply);
      say({ text: `Инструмент «${name()}» добавлен. Чтобы модель его получила, отметьте его в навыке.` });
      props.onClose();
    });
  };
  return (
    <Modal title={`Копия ${props.tool.name}`} onClose={props.onClose}>
      <form class="mform" ref={box} onSubmit={add}>
        <p class="hint">Описание, параметры, подключения и скрипт копируются как есть.</p>
        <div class="grid">
          <Text label="Имя для модели (латиница)" value={name()} error={tried() && nameError()} onValue={(v) => setName(v.trim())} />
          <PluginChoice choice={choice} showErrors={tried()} />
        </div>
        <Actions error={act.error()} busy={act.busy()} disabled={!scriptsEditable()} action="Скопировать" onClose={props.onClose} />
      </form>
    </Modal>
  );
}

const KINDS = [
  { kind: "http", title: "HTTP-запрос", text: "Запрос к HTTP-подключению по шаблону: адрес, параметры, тело и указатель на результат." },
  { kind: "ha_script", title: "Скрипт Home Assistant", text: "Импорт скриптов из Home Assistant: поля скрипта становятся параметрами." },
  { kind: "mcp", title: "Из MCP-подключения", text: "Отметить инструменты, которые объявил MCP-сервер, и добавить их в навык." },
  { kind: "rhai", title: "Скрипт Rhai", text: "Свой код в песочнице: запросы через подключения, Home Assistant, громкость, таймеры." },
];
const mcpConnections = () => all(cfg, "connections").filter((c) => c.type === "mcp");
const haConfigured = () => !!cfg.plugins?.home_assistant?.connections?.home_assistant;
const blocked = (kind) =>
  ({
    http: !httpConnections().length && "Сначала добавьте HTTP-подключение.",
    ha_script: !haConfigured() && "Сначала настройте подключение Home Assistant.",
    mcp: !mcpConnections().length && "Сначала добавьте MCP-подключение.",
  })[kind];

/** «Добавить инструмент»: a kind, then its form. `plugin` fixes the user plugin. */
export function ToolDialog(props) {
  const [kind, setKind] = createSignal(null);
  const act = useAction(props.guard);
  const pick = (k) => {
    if (k !== "ha_script") return setKind(k);
    act.run(async () => {
      await loadScripts();
      props.onClose();
    });
  };
  const title = () => KINDS.find((k) => k.kind === kind())?.title;
  return (
    <Modal title={title() ? `Новый инструмент: ${title()}` : "Новый инструмент"} class="wide" onClose={props.onClose}>
      <Show when={kind()} keyed fallback={<KindPicker act={act} onPick={pick} />}>
        {(k) =>
          k === "mcp" ? (
            <McpForm plugin={props.plugin} guard={props.guard} onBack={() => setKind(null)} onClose={props.onClose} />
          ) : (
            <ToolForm kind={k} plugin={props.plugin} guard={props.guard} onBack={() => setKind(null)} onClose={props.onClose} />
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
    <>
      <div class="picks" ref={box}>
        <For each={KINDS}>
          {(k) => (
            <button type="button" class="pick" disabled={!!blocked(k.kind) || props.act.busy()} onClick={() => props.onPick(k.kind)}>
              <b>{k.title}</b>
              <span>{k.text}</span>
              <Show when={blocked(k.kind)}>
                <em>{blocked(k.kind)}</em>
              </Show>
              <Show when={k.kind === "rhai" && !scriptsEditable()}>
                <em>Только когда панель открыта по HTTPS.</em>
              </Show>
            </button>
          )}
        </For>
      </div>
      <ErrorText error={props.act.error()} />
    </>
  );
}

function Back(props) {
  return (
    <button type="button" class="link back" onClick={props.onBack}>
      ← Другой вид
    </button>
  );
}

function ToolForm(props) {
  let box;
  focusFirst(() => box);
  const rhai = props.kind === "rhai";
  const first = httpConnections()[0];
  const [draft, setDraft] = createStore(
    rhai
      ? { description: "", parameters: { type: "object", properties: {} }, implementation: { kind: "rhai", script: RHAI_TEMPLATE } }
      : {
          description: "",
          uses: [first.id],
          parameters: { type: "object", properties: {} },
          implementation: { kind: "http", method: "GET", url: "/" },
        },
  );
  const bind = storeBind(draft, setDraft);
  const [name, setName] = createSignal("");
  const choice = createPluginChoice({ fixed: props.plugin, initial: rhai ? undefined : first.plugin });
  const [tried, setTried] = createSignal(false);
  const act = useAction(props.guard);
  const nameError = () => idProblem(name(), all(cfg, "tools").map((t) => t.name));
  const descriptionError = () => !draft.description?.trim() && "Опишите, что делает инструмент: модель выбирает по описанию.";
  const apply = (c) => {
    choice.apply(c);
    setPath(c, `plugins.${choice.id()}.tools.${name()}`, structuredClone(snapshot(draft)));
  };
  const add = (e) => {
    e.preventDefault();
    setTried(true);
    if (nameError() || descriptionError() || choice.problem()) return;
    act.run(async () => {
      await checkPlugin(apply, choice.id());
      edit(apply);
      say({ text: `Инструмент «${name()}» добавлен. Чтобы модель его получила, отметьте его в навыке.` });
      props.onClose();
    });
  };
  return (
    <form class="mform" ref={box} onSubmit={add}>
      <Back onBack={props.onBack} />
      <div class="grid">
        <Text
          label="Имя для модели (латиница)"
          placeholder={rhai ? "watering_advice" : "exchange_rate"}
          value={name()}
          error={tried() && nameError()}
          onValue={(v) => setName(v.trim())}
        />
        <PluginChoice choice={choice} showErrors={tried()} />
      </div>
      <Show when={rhai} fallback={<HttpToolFields bind={bind} descriptionError={tried() && descriptionError()} />}>
        <RhaiToolFields bind={bind} descriptionError={tried() && descriptionError()} />
      </Show>
      <TryOut
        name={name()}
        params={Object.keys(draft.parameters?.properties ?? {})}
        conn={draft.uses?.[0]}
        config={() => merged(apply)}
        guard={props.guard}
        rhai={rhai}
        disabled={!!nameError() || !!choice.problem() || (rhai && !scriptsEditable())}
      />
      <Actions error={act.error()} busy={act.busy()} disabled={rhai && !scriptsEditable()} onClose={props.onClose} />
    </form>
  );
}

const NEW_SKILL = "__new";

function McpForm(props) {
  let box;
  focusFirst(() => box);
  const conns = mcpConnections();
  const [conn, setConn] = createSignal(conns.find((c) => !props.plugin || c.plugin === props.plugin)?.id ?? conns[0].id);
  const connPlugin = () => conns.find((c) => c.id === conn())?.plugin;
  const [picked, setPicked] = createSignal([]);
  const userSkills = () => all(cfg, "skills").filter((s) => !s.builtin && (!props.plugin || s.plugin === props.plugin));
  const [target, setTarget] = createSignal(NEW_SKILL);
  const named = createNamed(() => `Инструменты ${conn()}`);
  const choice = createPluginChoice({ fixed: props.plugin, initial: connPlugin() });
  const [tried, setTried] = createSignal(false);
  const act = useAction(props.guard);
  const listed = () => mcpLists()[conn()];
  const skill = () => userSkills().find((s) => s.id === target());
  const already = (name) => skill()?.tools.includes(name);
  const refresh = () =>
    act.run(async () => {
      const resp = await api("/api/mcp/tools", { config: snapshot(cfg), connection: conn(), key: newConnKeys[conn()] });
      setMcpList(conn(), (await resp.json()).tools);
    });
  const switchTo = (id) => {
    setConn(id);
    setPicked([]);
    if (!mcpLists()[id]) refresh();
  };
  onSettled(() => {
    if (!listed()) refresh();
  });
  const toggle = (name, on) => setPicked((p) => (on ? [...p, name] : p.filter((x) => x !== name)));
  const problem = () =>
    (!picked().length && "Отметьте хотя бы один инструмент.") ||
    (target() === NEW_SKILL &&
      (idProblem(named.id(), all(cfg, "skills").map((s) => s.id)) || choice.problem()));
  const pluginOf = () => (target() === NEW_SKILL ? choice.id() : skill().plugin);
  const apply = (c) => {
    if (target() !== NEW_SKILL) {
      const path = `plugins.${skill().plugin}.skills.${skill().id}.tools`;
      return setPath(c, path, [...new Set([...(getPath(c, path) ?? []), ...picked()])]);
    }
    choice.apply(c);
    setPath(c, `plugins.${choice.id()}.skills.${named.id()}`, { title: named.shown().trim(), tools: picked() });
  };
  const add = (e) => {
    e.preventDefault();
    setTried(true);
    if (problem()) return;
    act.run(async () => {
      await checkPlugin(apply, pluginOf());
      edit(apply);
      say({ text: `Инструментов добавлено в навык: ${picked().length}. Они заработают после сохранения.` });
      props.onClose();
    });
  };
  return (
    <form class="mform" ref={box} onSubmit={add}>
      <Back onBack={props.onBack} />
      <p class="hint">
        Инструменты MCP-сервера не хранятся в конфиге: их объявляет сервер. Модель получит отмеченные, когда они
        будут в навыке.
      </p>
      <div class="grid">
        <Pick label="Подключение" options={conns.map((c) => c.id)} value={conn()} onValue={switchTo} />
      </div>
      <div class="bar">
        <span class="hint grow">
          {listed() ? `Сервер объявил инструментов: ${listed().length}.` : "Список ещё не получен."}
        </span>
        <button type="button" disabled={act.busy()} onClick={refresh}>
          {act.busy() ? "Запрашиваю…" : "Обновить список"}
        </button>
      </div>
      <Show when={listed()?.length}>
        <div class="picklist" role="group" aria-label="Инструменты сервера">
          <For each={listed()} keyed={(t) => t.name}>
            {(t) => (
              <label class="pickrow">
                <input
                  type="checkbox"
                  checked={already(t().name) || picked().includes(t().name)}
                  disabled={already(t().name)}
                  onChange={(e) => toggle(t().name, e.currentTarget.checked)}
                />
                <span class="about grow">
                  <code class="name">{t().name}</code>
                  <Show when={t().title || t().description}>
                    <span class="hint">{t().title || t().description.split("\n")[0]}</span>
                  </Show>
                </span>
                <Show when={already(t().name)}>
                  <span class="badge">уже в навыке</span>
                </Show>
              </label>
            )}
          </For>
        </div>
      </Show>
      <div class="grid">
        <Pick
          label="В навык"
          options={[NEW_SKILL, ...userSkills().map((s) => s.id)]}
          labels={{ [NEW_SKILL]: "Новый навык…", ...Object.fromEntries(userSkills().map((s) => [s.id, s.title])) }}
          value={target()}
          onValue={setTarget}
        />
        <Show when={target() === NEW_SKILL}>
          <TitleId named={named} label="Название навыка" idLabel="Id навыка" placeholder={named.shown()} />
          <PluginChoice choice={choice} showErrors={tried()} />
        </Show>
      </div>
      <Actions error={act.error() || (tried() && problem()) || ""} busy={act.busy()} onClose={props.onClose} />
    </form>
  );
}
