import { createSignal, For, Show, onSettled } from "solid-js";
import { api } from "./api.js";
import { INTEGRATIONS, SKILLS, skillsOfTool } from "./catalog.js";

const KNOWN = [...new Set(SKILLS.flatMap((s) => s.tools))];

export function Tools(props) {
  const [tools, setTools] = createSignal(null);
  const refresh = () =>
    props.guard(async () => {
      const data = await (await api("/api/tools")).json();
      setTools(data.tools.map((t) => t.function));
    });
  onSettled(() => {
    refresh();
  });
  const offered = () => new Set((tools() ?? []).map((t) => t.name));
  const missing = () => KNOWN.filter((n) => !offered().has(n));

  return (
    <section>
      <div class="bar">
        <p class="hint grow">
          Функции, которые модель видит сейчас, с описаниями ровно в том виде, в каком она их получает. Список берётся у
          запущенного stationd, поэтому несохранённые правки в нём ещё не видны.
        </p>
        <button onClick={refresh}>Обновить</button>
      </div>
      <Show when={tools()} fallback={<p class="hint">Загрузка…</p>}>
        <For each={tools()}>{(t) => <Tool name={t.name} description={t.description} />}</For>
        <Show when={missing().length}>
          <h3>Сейчас не предлагаются</h3>
          <p class="hint">
            Навык выключен, интеграция не подключена или, для Home Assistant, на колонке нет файла токена.
          </p>
          <For each={missing()}>{(n) => <Tool name={n} off />}</For>
        </Show>
      </Show>
    </section>
  );
}

function Tool(props) {
  const skills = skillsOfTool(props.name);
  const integrations = [...new Set(skills.flatMap((s) => [s.integration, s.also].filter(Boolean)))];
  const lines = () => (props.description ?? "").split("\n");
  return (
    <div class={["row", "tool", { off: props.off }]}>
      <div class="about">
        <code class="name">{props.name}</code>
        <Show when={props.description}>
          <span>{lines()[0]}</span>
        </Show>
        <Show when={lines().length > 1}>
          <details>
            <summary class="hint">Полное описание</summary>
            <pre class="raw">{props.description}</pre>
          </details>
        </Show>
      </div>
      <div class="about">
        <span class="hint">
          Навык:{" "}
          <a href="#skills">{skills.map((s) => s.title).join(", ") || "—"}</a>
        </span>
        <span class="hint">
          Интеграция:{" "}
          <a href="#integrations">{integrations.map((i) => INTEGRATIONS[i].title).join(", ") || "—"}</a>
        </span>
      </div>
    </div>
  );
}
