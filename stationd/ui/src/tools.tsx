import "./skills.css";
import type { JSX } from "@solidjs/web";
import { createSignal, createStore, For, Show, onSettled, snapshot } from "solid-js";
import { apiJson } from "./api.ts";
import { Actions, PluginChoice, createPluginChoice, focusFirst, loadScripts } from "./create.tsx";
import type { ActionState } from "./dialog.tsx";
import { ErrorText, Modal, TitleId, checkPlugin, createNamed, idProblem, merged, say, useAction } from "./dialog.tsx";
import { Check, More, Pick, Text } from "./fields.tsx";
import { all, mcpLists, missing, setMcpList, skillsUsing } from "./model.ts";
import { href, route } from "./nav.ts";
import {
  CodeArea,
  FillerPick,
  HttpToolFields,
  McpToolInfo,
  McpTryOut,
  NO_TLS,
  RHAI_TEMPLATE,
  RhaiToolFields,
  ScriptToolEditor,
  StateText,
  TryOut,
  cfgBind,
  httpConnections,
  removeTool,
  scriptsEditable,
  storeBind,
  toolKind,
  toolState,
} from "./plugedit.tsx";
import { cfg, edit, getPath, newConnKeys, setPath } from "./state.ts";
import type {
  GuardFn,
  McpToolsResponse,
  OfferedToolFunction,
  PluginToolView,
  StationConfig,
  ToolConfig,
  ToolKind,
  ToolsResponse,
} from "./types.ts";

export const plural = (n: number, one: string, few: string, many: string): string => {
  const d = n % 10;
  const h = n % 100;
  return d === 1 && h !== 11 ? one : d >= 2 && d <= 4 && (h < 12 || h > 14) ? few : many;
};

const HIDE_KEY = "stationd-hide-builtin";
const [hideBuiltin, setHideBuiltinSignal] = createSignal<boolean>(
  (() => {
    try {
      return localStorage.getItem(HIDE_KEY) === "1";
    } catch {
      return false;
    }
  })(),
);
/** Whether both lists show only the user's own skills and tools; kept between visits. */
export { hideBuiltin };

function setHideBuiltin(on: boolean): void {
  setHideBuiltinSignal(on);
  try {
    localStorage.setItem(HIDE_KEY, on ? "1" : "0");
  } catch {
    // Ignore storage errors in restricted contexts.
  }
}

const isToolsTab = (): boolean => route().rest[0] === "tools";

/** «Навыки | Инструменты» above both lists, with the switch that hides built-in ones. */
export function Seg(): JSX.Element {
  return (
    <div class="seg-row">
      <nav class="seg" aria-label="Навыки и инструменты">
        <a href={href("skills")} aria-current={isToolsTab() ? undefined : "page"}>
          Навыки
        </a>
        <a href={href("skills", "tools")} aria-current={isToolsTab() ? "page" : undefined}>
          Инструменты
        </a>
      </nav>
      <Check label="Скрыть встроенные" value={hideBuiltin()} onValue={setHideBuiltin} />
    </div>
  );
}

export function NotFound(props: { text: string }): JSX.Element {
  return (
    <div class="card">
      <p class="hint">{props.text}</p>
      <a href={href("skills")}>К навыкам</a>
    </div>
  );
}

const firstLine = (text: string | undefined): string => (text ?? "").split("\n")[0] ?? "";
const toolByName = (name: string): PluginToolView | undefined => all(cfg, "tools").find((t) => t.name === name);
const toolHref = (t: PluginToolView): string => href("skills", "tool", t.plugin, t.name);
const inUse = (name: string): boolean => skillsUsing(cfg, name).some((s) => s.enabled);

export function ToolList(props: { guard: GuardFn; refresh: () => Promise<void> }): JSX.Element {
  const [query, setQuery] = createSignal("");
  const [adding, setAdding] = createSignal(false);
  const fits = (t: PluginToolView): boolean => {
    const q = query().trim().toLowerCase();
    return !q || [t.name, t.title, t.description].some((x) => x?.toLowerCase().includes(q));
  };
  const names = (used: boolean): Array<string> =>
    all(cfg, "tools").flatMap((t) => (inUse(t.name) === used && fits(t) && !(hideBuiltin() && t.builtin) ? [t.name] : []));
  return (
    <section>
      <div class="head">
        <h1>Навыки</h1>
        <input
          type="search"
          placeholder="Поиск"
          aria-label="Поиск инструментов"
          value={query()}
          onInput={(e) => setQuery(e.currentTarget.value)}
        />
        <button type="button" onClick={() => void props.refresh()}>
          Обновить
        </button>
        <button type="button" class="primary" onClick={() => setAdding(true)}>
          + Добавить
        </button>
      </div>
      <Seg />
      <Show when={adding()}>
        <ToolDialog guard={props.guard} onClose={() => setAdding(false)} />
      </Show>
      <div class="card flush scroll">
        <table class="t">
          <thead>
            <tr>
              <th scope="col">Инструмент</th>
              <th scope="col">Как работает</th>
              <th scope="col">Состояние</th>
              <th scope="col">В навыках</th>
            </tr>
          </thead>
          <tbody>
            <For
              each={names(true)}
              fallback={
                <tr>
                  <td colspan="4" class="hint">
                    {query()
                      ? "Ничего не найдено."
                      : hideBuiltin()
                        ? "Своих инструментов во включённых навыках нет."
                        : "Ни один включённый навык не даёт модели инструментов."}
                  </td>
                </tr>
              }
            >
              {(name) => <ToolRow name={name} />}
            </For>
          </tbody>
        </table>
      </div>
      <Show when={names(false).length > 0}>
        <section class="card flush" aria-labelledby="unused-h">
          <header>
            <h2 id="unused-h">Не используются</h2>
            <span class="hint">нет во включённых навыках — модель их не видит</span>
          </header>
          <For each={names(false)}>{(name) => <UnusedRow name={name} />}</For>
        </section>
      </Show>
    </section>
  );
}

function ToolRow(props: { name: string }): JSX.Element {
  return (
    <Show when={toolByName(props.name)}>
      {(t) => (
        <tr>
          <td class="tcell">
            <a href={toolHref(t())}>
              <code class="tname">{t().name}</code>
            </a>
            <Show when={t().title || t().description}>
              <div class="hint ell">{t().title || firstLine(t().description)}</div>
            </Show>
          </td>
          <td class="hint">{toolKind(t())}</td>
          <td>
            <StateText s={toolState(t().name)} />
          </td>
          <td>
            <SkillLinks name={t().name} />
          </td>
        </tr>
      )}
    </Show>
  );
}

function SkillLinks(props: { name: string }): JSX.Element {
  return (
    <For each={skillsUsing(cfg, props.name)} fallback={<span class="hint">—</span>}>
      {(s, i) => (
        <>
          {i() ? ", " : ""}
          <a href={href("skills", "skill", s.plugin, s.id)} class={{ off: !s.enabled }}>
            {s.title}
          </a>
          {s.enabled ? "" : " (выкл)"}
        </>
      )}
    </For>
  );
}

function UnusedRow(props: { name: string }): JSX.Element {
  const why = (): string => {
    const st = toolState(props.name);
    const own = missing(cfg, props.name) || (skillsUsing(cfg, props.name).length > 0 ? "навык выключен" : "нет в навыках");
    return st.dot === "bad" && st.text !== own ? `${own} · ${st.text}` : own;
  };
  return (
    <Show when={toolByName(props.name)}>
      {(t) => (
        <div class="li">
          <a href={toolHref(t())}>
            <code class="tname">{t().name}</code>
          </a>
          <span class="hint grow">{toolKind(t())}</span>
          <span class="hint">{why()}</span>
          <a href={toolHref(t())}>Добавить в навык</a>
        </div>
      )}
    </Show>
  );
}

export function ToolPage(props: { plugin: string; name: string; guard: GuardFn }): JSX.Element {
  const tool = (): PluginToolView | undefined => all(cfg, "tools").find((x) => x.plugin === props.plugin && x.name === props.name);
  const skills = () => skillsUsing(cfg, props.name);
  const addable = () => all(cfg, "skills").filter((s) => !s.builtin && !s.tools.includes(props.name));
  const bind = cfgBind(`plugins.${props.plugin}.tools.${props.name}`);
  const state = () => toolState(props.name);
  const [offered, setOffered] = createSignal<Array<OfferedToolFunction> | null>(null);
  const live = (): Array<OfferedToolFunction> =>
    (offered() ?? []).filter((f) => f.name === props.name || f.name.startsWith(`${props.name}__`));
  onSettled(() => {
    window.scrollTo(0, 0);
    void props.guard(async () => {
      const res = await apiJson<ToolsResponse>("/api/tools");
      setOffered(res.tools.map((x) => x.function));
    });
  });
  const addTo = (e: Event & { currentTarget: HTMLSelectElement }): void => {
    const s = addable().find((x) => x.id === e.currentTarget.value);
    e.currentTarget.value = "";
    if (!s) {
      return;
    }
    edit((c) => {
      const path = `plugins.${s.plugin}.skills.${s.id}.tools`;
      const prev = getPath(c, path);
      const list = Array.isArray(prev) ? prev.filter((x): x is string => typeof x === "string") : [];
      setPath(c, path, [...list, props.name]);
    });
  };
  const remove = async (): Promise<void> => {
    if (await removeTool(props.plugin, props.name)) {
      location.hash = href("skills", "tools");
    }
  };
  const kind = (): "builtin" | ToolKind | undefined => {
    const t = tool();
    return t?.builtin ? "builtin" : t?.kind;
  };
  return (
    <section>
      <Show when={tool()} fallback={<NotFound text="Такого инструмента нет." />}>
        {(t) => (
          <>
            <div class="head">
              <div class="title">
                <nav class="crumbs" aria-label="Навигация">
                  <a href={href("skills")}>Навыки</a> / <a href={href("skills", "tools")}>Инструменты</a>
                </nav>
                <h1>
                  <code class="h1code">{t().name}</code>
                </h1>
              </div>
              <span class="hint">{toolKind(t())}</span>
              <Show when={!t().builtin && t().kind !== "mcp"}>
                <button type="button" class="danger" onClick={() => void remove()}>
                  Удалить
                </button>
              </Show>
            </div>
            <div class="card usedin">
              <span class="hint">Используется в навыках:</span>
              <For each={skills()} fallback={<span>ни в одном</span>}>
                {(s, i) => (
                  <>
                    {i() ? <span class="hint">·</span> : ""}
                    <a href={href("skills", "skill", s.plugin, s.id)}>{s.title}</a>
                  </>
                )}
              </For>
              <span class="grow" />
              <Show when={skills().length > 1 && !t().builtin && t().kind !== "mcp"}>
                <span class="hint">правка изменит его во всех</span>
              </Show>
              <Show when={addable().length > 0}>
                <select class="addto" aria-label="Добавить в навык" onChange={addTo}>
                  <option value="">+ В навык…</option>
                  <For each={addable()}>{(s) => <option value={s.id}>{s.title}</option>}</For>
                </select>
              </Show>
            </div>
            <Show when={state().dot === "bad"}>
              <p class="alert bad">
                Не работает · {state().text}
                {state().error ? ` · ${state().error}` : ""}
              </p>
            </Show>
            <Show when={kind() === "http"}>
              <div class="split tool">
                <section class="card" aria-label="Настройка инструмента">
                  <HttpToolFields bind={bind} />
                  <FillerPick bind={bind} />
                </section>
                <CheckCard>
                  <TryOut plugin={props.plugin} name={props.name} guard={props.guard} />
                </CheckCard>
              </div>
            </Show>
            <Show when={kind() === "rhai"}>
              <div class="split tool">
                <section class="card" aria-label="Скрипт">
                  <RhaiToolFields bind={bind} />
                </section>
                <div class="col">
                  <CheckCard>
                    <TryOut plugin={props.plugin} name={props.name} guard={props.guard} rhai />
                  </CheckCard>
                  <section class="card" aria-label="Поведение">
                    <FillerPick bind={bind} />
                  </section>
                </div>
              </div>
            </Show>
            <Show when={kind() === "ha_script"}>
              <section class="card" aria-label="Скрипт Home Assistant">
                <ScriptToolEditor plugin={props.plugin} name={props.name} />
              </section>
            </Show>
            <Show when={kind() === "mcp"}>
              <div class="split tool">
                <section class="card" aria-label="Инструмент MCP">
                  <McpToolInfo tool={t()} />
                  <p class="hint">Описание и параметры объявляет MCP-сервер, здесь они не меняются.</p>
                </section>
                <Show when={!t().missing}>
                  <CheckCard>
                    <McpTryOut tool={t()} guard={props.guard} />
                  </CheckCard>
                </Show>
              </div>
            </Show>
            <Show when={kind() === "builtin"}>
              <section class="card" aria-label="Встроенный инструмент">
                <pre class="about-text">{t().description}</pre>
                <Show when={t().params.length > 0}>
                  <dl class="facts plain">
                    <For each={Object.entries(t().manifest?.parameters?.properties ?? {})}>
                      {([name, p]) => (
                        <div>
                          <dt>
                            <code>{name}</code>
                          </dt>
                          <dd>{p.description ?? p.type}</dd>
                        </div>
                      )}
                    </For>
                  </dl>
                </Show>
                <Show when={t().script} fallback={<p class="hint">Встроенный инструмент, только чтение.</p>}>
                  <BuiltinScript tool={t()} guard={props.guard} />
                </Show>
              </section>
            </Show>
            <Show when={offered()}>
              <More label="Как его видит модель">
                <For each={live()} fallback={<p>Сейчас модели не предлагается.</p>}>
                  {(f) => (
                    <>
                      <code>{f.name}</code>
                      <pre class="raw">{f.description}</pre>
                    </>
                  )}
                </For>
                <p>Это сохранённый конфиг: несохранённые правки здесь ещё не видны.</p>
              </More>
            </Show>
          </>
        )}
      </Show>
    </section>
  );
}

function CheckCard(props: { children: JSX.Element }): JSX.Element {
  return (
    <section class="card check-card" aria-labelledby="try-h">
      <h2 id="try-h">Проверка</h2>
      {props.children}
    </section>
  );
}

/** A built-in tool's script, read-only, with a way to start a tool of one's own from it. */
function BuiltinScript(props: { tool: PluginToolView; guard: GuardFn }): JSX.Element {
  const [copying, setCopying] = createSignal(false);
  return (
    <div class="pad">
      <CodeArea label="Скрипт Rhai (встроенный, только чтение)" value={props.tool.script} readOnly />
      <div class="bar">
        <p class="hint grow">
          Встроенный инструмент делает ровно это. Копия в своём пакете работает так же и правится как любой скрипт Rhai; встроенный при этом
          не меняется.
        </p>
        <button type="button" onClick={() => setCopying(true)} disabled={!scriptsEditable()}>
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

function CopyDialog(props: { tool: PluginToolView; guard: GuardFn; onClose: () => void }): JSX.Element {
  let box: HTMLFormElement | undefined;
  focusFirst(() => box);
  const [name, setName] = createSignal(`my_${props.tool.name}`);
  const choice = createPluginChoice();
  const [tried, setTried] = createSignal(false);
  const act = useAction(props.guard);
  const nameError = (): string =>
    idProblem(
      name(),
      all(cfg, "tools").map((t) => t.name),
    );
  const apply = (c: StationConfig): void => {
    choice.apply(c);
    if (!props.tool.manifest) {
      return;
    }
    c.plugins ??= {};
    const targetPlugin = (c.plugins[choice.id()] ??= {});
    targetPlugin.tools ??= {};
    targetPlugin.tools[name()] = structuredClone(props.tool.manifest);
  };
  const add = (e: SubmitEvent): void => {
    e.preventDefault();
    setTried(true);
    if (nameError() || choice.problem()) {
      return;
    }
    void act.run(async () => {
      await checkPlugin(apply, choice.id());
      edit(apply);
      say({ text: `Инструмент «${name()}» добавлен. Чтобы модель его получила, отметьте его в навыке.` });
      props.onClose();
    });
  };
  return (
    <Modal title={`Копия ${props.tool.name}`} onClose={props.onClose}>
      <form class="mform" ref={box} onSubmit={add}>
        <p class="hint">Инструмент копируется как есть: описание, параметры, подключения, скрипт с его definition() и таймаут.</p>
        <div class="grid">
          <Text label="Имя для модели (латиница)" value={name()} error={tried() && nameError()} onValue={(v) => setName(v.trim())} />
          <PluginChoice choice={choice} showErrors={tried()} />
        </div>
        <Actions error={act.error()} busy={act.busy()} disabled={!scriptsEditable()} action="Скопировать" onClose={props.onClose} />
      </form>
    </Modal>
  );
}

const KINDS: ReadonlyArray<{ kind: ToolKind; title: string; text: string }> = [
  { kind: "http", title: "HTTP-запрос", text: "Запрос к HTTP-подключению по шаблону: адрес, параметры, тело и указатель на результат." },
  { kind: "ha_script", title: "Скрипт Home Assistant", text: "Импорт скриптов из Home Assistant: поля скрипта становятся параметрами." },
  { kind: "mcp", title: "Из MCP-подключения", text: "Отметить инструменты, которые объявил MCP-сервер, и добавить их в навык." },
  { kind: "rhai", title: "Скрипт Rhai", text: "Свой код в песочнице: запросы через подключения, Home Assistant, громкость, таймеры." },
];
const mcpConnections = () => all(cfg, "connections").filter((c) => c.type === "mcp");
const haConfigured = (): boolean => Boolean(cfg.plugins?.home_assistant?.connections?.home_assistant);
const blocked = (kind: ToolKind): string | false => {
  switch (kind) {
    case "http":
      return httpConnections().length === 0 && "Сначала добавьте HTTP-подключение.";
    case "ha_script":
      return !haConfigured() && "Сначала настройте подключение Home Assistant.";
    case "mcp":
      return mcpConnections().length === 0 && "Сначала добавьте MCP-подключение.";
    case "rhai":
      return false;
  }
};

/** «Добавить инструмент»: a kind, then its form. `plugin` fixes the user plugin. */
export function ToolDialog(props: { plugin?: string; guard: GuardFn; onClose: () => void }): JSX.Element {
  const [kind, setKind] = createSignal<ToolKind | null>(null);
  const act = useAction(props.guard);
  const pick = (k: ToolKind): void => {
    if (k !== "ha_script") {
      setKind(k);
      return;
    }
    void act.run(async () => {
      await loadScripts();
      props.onClose();
    });
  };
  const title = () => KINDS.find((k) => k.kind === kind())?.title;
  return (
    <Modal title={title() ? `Новый инструмент: ${title() ?? ""}` : "Новый инструмент"} class="wide" onClose={props.onClose}>
      <Show when={kind()} keyed fallback={<KindPicker act={act} onPick={pick} />}>
        {(k) =>
          k === "mcp" ? (
            <McpForm plugin={props.plugin} guard={props.guard} onBack={() => setKind(null)} onClose={props.onClose} />
          ) : (
            <ToolForm
              kind={k === "rhai" ? "rhai" : "http"}
              plugin={props.plugin}
              guard={props.guard}
              onBack={() => setKind(null)}
              onClose={props.onClose}
            />
          )
        }
      </Show>
    </Modal>
  );
}

function KindPicker(props: { act: ActionState; onPick: (kind: ToolKind) => void }): JSX.Element {
  let box: HTMLDivElement | undefined;
  focusFirst(() => box);
  return (
    <>
      <div class="picks" ref={box}>
        <For each={KINDS}>
          {(k) => (
            <button type="button" class="pick" disabled={Boolean(blocked(k.kind)) || props.act.busy()} onClick={() => props.onPick(k.kind)}>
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

function Back(props: { onBack: () => void }): JSX.Element {
  return (
    <button type="button" class="link back" onClick={props.onBack}>
      ← Другой вид
    </button>
  );
}

function ToolForm(props: { kind: "http" | "rhai"; plugin?: string; guard: GuardFn; onBack: () => void; onClose: () => void }): JSX.Element {
  let box: HTMLFormElement | undefined;
  focusFirst(() => box);
  const rhai = props.kind === "rhai";
  const first = httpConnections()[0];
  const [draft, setDraft] = createStore<ToolConfig>(
    rhai
      ? { description: "", parameters: { type: "object", properties: {} }, implementation: { kind: "rhai", script: RHAI_TEMPLATE } }
      : {
          description: "",
          uses: first ? [first.id] : [],
          parameters: { type: "object", properties: {} },
          implementation: { kind: "http", method: "GET", url: "/" },
        },
  );
  const bind = storeBind(draft, setDraft);
  const [name, setName] = createSignal("");
  const choice = createPluginChoice({ fixed: props.plugin, initial: rhai ? undefined : first?.plugin });
  const [tried, setTried] = createSignal(false);
  const act = useAction(props.guard);
  const nameError = (): string =>
    idProblem(
      name(),
      all(cfg, "tools").map((t) => t.name),
    );
  const descriptionError = (): string | false =>
    !draft.description?.trim() && "Опишите, что делает инструмент: модель выбирает по описанию.";
  const apply = (c: StationConfig): void => {
    choice.apply(c);
    c.plugins ??= {};
    const targetPlugin = (c.plugins[choice.id()] ??= {});
    targetPlugin.tools ??= {};
    targetPlugin.tools[name()] = structuredClone(snapshot(draft));
  };
  const add = (e: SubmitEvent): void => {
    e.preventDefault();
    setTried(true);
    if (nameError() || descriptionError() || choice.problem()) {
      return;
    }
    void act.run(async () => {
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
        disabled={Boolean(nameError()) || Boolean(choice.problem()) || (rhai && !scriptsEditable())}
      />
      <Actions error={act.error()} busy={act.busy()} disabled={rhai && !scriptsEditable()} onClose={props.onClose} />
    </form>
  );
}

const NEW_SKILL = "__new";

function McpForm(props: { plugin?: string; guard: GuardFn; onBack: () => void; onClose: () => void }): JSX.Element {
  let box: HTMLFormElement | undefined;
  focusFirst(() => box);
  const conns = mcpConnections();
  const [conn, setConn] = createSignal(conns.find((c) => !props.plugin || c.plugin === props.plugin)?.id ?? conns[0]?.id ?? "");
  const connPlugin = (): string | undefined => conns.find((c) => c.id === conn())?.plugin;
  const [picked, setPicked] = createSignal<Array<string>>([]);
  const userSkills = () => all(cfg, "skills").filter((s) => !s.builtin && (!props.plugin || s.plugin === props.plugin));
  const [target, setTarget] = createSignal(NEW_SKILL);
  const named = createNamed(() => `Инструменты ${conn()}`);
  const choice = createPluginChoice({ fixed: props.plugin, initial: connPlugin() });
  const [tried, setTried] = createSignal(false);
  const act = useAction(props.guard);
  const listed = () => mcpLists()[conn()];
  const skill = () => userSkills().find((s) => s.id === target());
  const already = (name: string): boolean => Boolean(skill()?.tools.includes(name));
  const refresh = (): Promise<void> =>
    act.run(async () => {
      const res = await apiJson<McpToolsResponse>("/api/mcp/tools", {
        config: snapshot(cfg),
        connection: conn(),
        key: newConnKeys[conn()],
      });
      setMcpList(conn(), res.tools);
    });
  const switchTo = (id: string): void => {
    setConn(id);
    setPicked([]);
    if (!mcpLists()[id]) {
      void refresh();
    }
  };
  onSettled(() => {
    if (!listed()) {
      void refresh();
    }
  });
  const toggle = (name: string, on: boolean): void => {
    setPicked((p) => (on ? [...p, name] : p.filter((x) => x !== name)));
  };
  const problem = (): string => {
    if (picked().length === 0) {
      return "Отметьте хотя бы один инструмент.";
    }
    if (target() === NEW_SKILL) {
      return (
        idProblem(
          named.id(),
          all(cfg, "skills").map((s) => s.id),
        ) || choice.problem()
      );
    }
    return "";
  };
  const pluginOf = (): string => (target() === NEW_SKILL ? choice.id() : (skill()?.plugin ?? ""));
  const apply = (c: StationConfig): void => {
    const targetSkill = skill();
    if (target() !== NEW_SKILL && targetSkill) {
      const path = `plugins.${targetSkill.plugin}.skills.${targetSkill.id}.tools`;
      const prev = getPath(c, path);
      const list = Array.isArray(prev) ? prev.filter((x): x is string => typeof x === "string") : [];
      setPath(c, path, [...new Set([...list, ...picked()])]);
      return;
    }
    choice.apply(c);
    setPath(c, `plugins.${choice.id()}.skills.${named.id()}`, { title: named.shown().trim(), tools: picked() });
  };
  const add = (e: SubmitEvent): void => {
    e.preventDefault();
    setTried(true);
    if (problem()) {
      return;
    }
    void act.run(async () => {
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
        Инструменты MCP-сервера не хранятся в конфиге: их объявляет сервер. Модель получит отмеченные, когда они будут в навыке.
      </p>
      <div class="grid">
        <Pick label="Подключение" options={conns.map((c) => c.id)} value={conn()} onValue={switchTo} />
      </div>
      <div class="bar">
        <span class="hint grow">{listed() ? `Сервер объявил инструментов: ${listed()?.length ?? 0}.` : "Список ещё не получен."}</span>
        <button type="button" disabled={act.busy()} onClick={() => void refresh()}>
          {act.busy() ? "Запрашиваю…" : "Обновить список"}
        </button>
      </div>
      <Show when={listed()?.length}>
        <div class="picklist" role="group" aria-label="Инструменты сервера">
          <For each={listed() ?? []} keyed={(t) => t.name}>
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
                    <span class="hint">{t().title || (t().description ?? "").split("\n")[0]}</span>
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
