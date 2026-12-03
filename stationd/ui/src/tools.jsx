import { createSignal, For, Show, onSettled } from "solid-js";
import { api } from "./api.js";
import { StateBadge } from "./connections.jsx";
import { HttpToolEditor, McpToolInfo, McpTryOut, RhaiToolEditor, ScriptToolEditor } from "./plugedit.jsx";
import { all, blockers, connectionState, connectionTitle, health, missing, skillsUsing } from "./model.js";
import { cfg } from "./state.js";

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

  return (
    <section>
      <div class="bar">
        <p class="hint grow">
          Функции, которые модель видит сейчас, с описаниями ровно в том виде, в каком она их получает. Инструмент
          предлагается, пока он есть во включённом навыке и все его подключения на связи. Список берётся у
          запущенного stationd, поэтому несохранённые правки в нём ещё не видны.
        </p>
        <button onClick={refresh}>Обновить</button>
      </div>
      <Show when={offered()} fallback={<p class="hint">Загрузка…</p>}>
        <For each={offered()}>{(t) => <Tool name={t.name} description={t.description} guard={props.guard} editor={live(base(t.name))?.name === t.name} />}</For>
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
      <Show when={tool()?.kind === "ha_script" && props.editor}>
        <details class="wide">
          <summary>Изменить</summary>
          <ScriptToolEditor plugin={tool().plugin} name={tool().name} />
        </details>
      </Show>
    </div>
  );
}
