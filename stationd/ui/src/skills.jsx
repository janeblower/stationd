import { For, Show } from "solid-js";
import { Check } from "./fields.jsx";
import { DEFAULT_HA_DOMAINS, INTEGRATIONS, LOCAL_ABILITIES, SKILLS, skillOn } from "./catalog.js";
import { cfg, edit, savedConfig } from "./state.js";

function toggle(s, on) {
  edit((c) => {
    if (s.domains) {
      const ha = c.skills.home_assistant;
      const rest = (ha.domains ?? DEFAULT_HA_DOMAINS).filter((d) => !s.domains.includes(d));
      ha.domains = on ? [...rest, ...s.domains] : rest;
      return;
    }
    c.skills ??= {};
    const rest = (c.skills.disabled ?? []).filter((n) => n !== s.name);
    if (on && rest.length) c.skills.disabled = rest;
    else if (on) delete c.skills.disabled;
    else c.skills.disabled = [...rest, s.name].sort();
    // Switching back must not leave an empty block the loaded config did not have.
    if (!Object.keys(c.skills).length && !savedConfig().skills) delete c.skills;
  });
}

export function Skills() {
  return (
    <section>
      <p class="hint">
        Что колонка умеет делать через stationd. Навык работает, когда включён и подключена его интеграция. Выключенный
        навык не тратит токены: модель не видит его инструментов.
      </p>
      <div class="skills">
        <For each={SKILLS}>{(s) => <SkillCard s={s} />}</For>
      </div>

      <h3>Работает на колонке без stationd</h3>
      <div class="card">
        <p class="hint">Эти команды колонка разбирает и выполняет сама, даже без сети. Здесь их не настроить.</p>
        <dl class="facts">
          <For each={LOCAL_ABILITIES}>
            {([name, examples]) => (
              <div>
                <dt>{name}</dt>
                <dd>{examples}</dd>
              </div>
            )}
          </For>
        </dl>
      </div>
    </section>
  );
}

function SkillCard(props) {
  const s = props.s;
  const integration = INTEGRATIONS[s.integration];
  const connected = () => integration.on(cfg);
  const on = () => skillOn(s, cfg);
  const changed = () => on() !== skillOn(s, savedConfig());
  return (
    <article class={["card", "skill", { changed: changed(), off: !on() }]}>
      <div class="bar">
        <b class="grow">{s.title}</b>
        <Check
          label={on() ? "Включён" : "Выключен"}
          value={on()}
          disabled={!connected()}
          onValue={(v) => toggle(s, v)}
        />
      </div>
      <p>{s.about}</p>
      <Show when={!connected()}>
        <p class="bad">
          Интеграция «{integration.title}» не подключена — <a href="#integrations">подключить</a>.
        </p>
      </Show>
      <ul class="examples">
        <For each={s.examples}>{(e) => <li>«{e}»</li>}</For>
      </ul>
      <div class="chips">
        <a class="badge" href="#integrations">
          {integration.title}
          {s.also ? ` + ${INTEGRATIONS[s.also].title}` : ""}
        </a>
        <span class="badge">через stationd и облако</span>
        <Show when={s.domains}>
          <span class="badge">домены HA: {s.domains.join(", ")}</span>
        </Show>
        <Show when={changed()}>
          <span class="badge warn">изменено</span>
        </Show>
      </div>
      <p class="hint">
        Инструменты:{" "}
        <For each={s.tools}>
          {(t, i) => (
            <>
              {i() ? ", " : ""}
              <a href="#tools">
                <code>{t}</code>
              </a>
            </>
          )}
        </For>
      </p>
    </article>
  );
}
