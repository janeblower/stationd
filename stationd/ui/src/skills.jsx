import { createSignal, For, Show, snapshot } from "solid-js";
import { api } from "./api.js";
import { Check, Lines } from "./fields.jsx";
import { CodeArea, SkillEditor, addConnection, addSkill, addTool, newPlugin } from "./plugedit.jsx";
import {
  LOCAL_ABILITIES,
  SKILL_STATES,
  all,
  blockers,
  connectionTitle,
  missing,
  plugins,
  skillState,
} from "./model.js";
import { cfg, edit, getPath, prune, savedConfig, setPath } from "./state.js";

const skillPath = (s) => `plugins.${s.plugin}.skills.${s.id}`;
const findSkill = (c, id) => all(c, "skills").find((s) => s.id === id);

// A built-in skill is written only while it differs from its default, so
// switching it back leaves no trace in the config.
function toggle(s, on) {
  edit((c) => {
    if (!s.builtin) return setPath(c, `${skillPath(s)}.enabled`, on);
    setPath(c, `${skillPath(s)}.enabled`, on ? undefined : false);
    prune(c, skillPath(s));
  });
}

function setDomains(s, domains) {
  edit((c) => {
    setPath(c, `${skillPath(s)}.ha_domains`, domains);
    prune(c, skillPath(s));
  });
}

export function Skills(props) {
  const [preview, setPreview] = createSignal(null);
  const [scripts, setScripts] = createSignal(null);
  const haConfigured = () => !!cfg.plugins?.home_assistant?.connections?.home_assistant;
  const loadScripts = () =>
    props.guard(async () => {
      setScripts((await (await api("/api/ha/scripts")).json()).scripts);
    });
  const groups = () => plugins(cfg).map((p) => p.id);
  return (
    <section>
      <div class="bar">
        <p class="hint grow">
          Что колонка умеет делать через stationd. Навык работает, когда он включён и подключения его инструментов на
          связи. Выключенный навык не тратит токены: модель не видит его инструментов.
        </p>
        <button onClick={props.refresh}>Обновить</button>
        <button onClick={newPlugin}>Новый плагин…</button>
        <ImportButton guard={props.guard} onPreview={setPreview} />
        <Show when={haConfigured()}>
          <button onClick={loadScripts}>Импорт скриптов HA</button>
        </Show>
      </div>
      <Show when={preview()}>
        <ImportPreview p={preview()} onClose={() => setPreview(null)} />
      </Show>
      <Show when={scripts()}>
        <ScriptImport scripts={scripts()} guard={props.guard} onClose={() => setScripts(null)} />
      </Show>
      <For each={groups()}>{(id) => <PluginGroup id={id} />}</For>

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

function PluginGroup(props) {
  const p = () => plugins(cfg).find((x) => x.id === props.id);
  const skillIds = () => (p()?.skills ?? []).map((s) => s.id);
  const remove = () => {
    if (!confirm(`Удалить плагин «${p().title}»?`)) return;
    edit((c) => {
      delete c.plugins[props.id];
      prune(c, "plugins");
    });
  };
  return (
    <Show when={p()}>
      <div class="bar plugin">
        <h3 class="grow">
          {p().title}
          <Show when={!p().builtin}>
            {" "}
            <span class="badge">плагин {props.id}</span>
          </Show>
        </h3>
        <Show when={!p().builtin}>
          <button class="small" onClick={() => addConnection(props.id)}>
            + Подключение
          </button>
          <button class="small" onClick={() => addConnection(props.id, "mcp")}>
            + MCP-сервер
          </button>
          <button class="small" onClick={() => addTool(props.id)}>
            + Инструмент
          </button>
          <button class="small" onClick={() => addTool(props.id, "rhai")}>
            + Скрипт Rhai
          </button>
          <button class="small" onClick={() => addSkill(props.id)}>
            + Навык
          </button>
          <button onClick={() => exportPlugin(props.id)}>Экспорт</button>
          <button class="ghost" onClick={remove}>
            Удалить
          </button>
        </Show>
      </div>
      <Show when={p().description}>
        <p class="hint">{p().description}</p>
      </Show>
      <div class="skills">
        <For each={skillIds()}>{(id) => <SkillCard id={id} />}</For>
      </div>
    </Show>
  );
}

function SkillCard(props) {
  const s = () => findSkill(cfg, props.id);
  const state = () => skillState(cfg, s());
  const changed = () => JSON.stringify(s()) !== JSON.stringify(findSkill(savedConfig(), props.id));
  const blocked = () => [...new Set(s().tools.flatMap((t) => blockers(cfg, t)))];
  const absent = () => s().tools.filter((t) => missing(cfg, t));
  return (
    <article class={["card", "skill", { changed: changed(), off: state() !== "ok" }]}>
      <div class="bar">
        <b class="grow">{s().title}</b>
        <Check label={s().enabled ? "Включён" : "Выключен"} value={s().enabled} onValue={(v) => toggle(s(), v)} />
      </div>
      <p>{s().description}</p>
      <Show when={s().enabled && blocked().length}>
        <p class="bad">
          {state() === "broken" ? "Не работает" : "Работает частично"}: подключение «{blocked().map((c) => connectionTitle(cfg, c)).join("», «")}» не
          настроено или недоступно — <a href="#connections">проверить</a>.
        </p>
      </Show>
      <Show when={s().enabled && absent().length}>
        <p class="bad">
          Не предлагаются: {absent().map((t) => `${t} — ${missing(cfg, t)}`).join("; ")}.
        </p>
      </Show>
      <ul class="examples">
        <For each={s().examples}>{(e) => <li>«{e}»</li>}</For>
      </ul>
      <div class="chips">
        <span class={["badge", { ok: state() === "ok", bad: state() === "broken", warn: state() === "degraded" }]}>
          {SKILL_STATES[state()]}
        </span>
        <span class="badge">{s().offline ? "работает без сети" : "через stationd и облако"}</span>
        <Show when={s().ha_domains.length && s().id !== "devices"}>
          <span class="badge">домены HA: {s().ha_domains.join(", ")}</span>
        </Show>
        <Show when={changed()}>
          <span class="badge warn">изменено</span>
        </Show>
      </div>
      <p class="hint">
        Инструменты:{" "}
        <For each={s().tools}>
          {(t, i) => (
            <>
              {i() ? ", " : ""}
              <a href="#tools" class={{ bad: s().enabled && (blockers(cfg, t).length || missing(cfg, t)) }}>
                <code>{t}</code>
              </a>
            </>
          )}
        </For>
      </p>
      <Show when={!s().builtin}>
        <details>
          <summary>Изменить</summary>
          <SkillEditor plugin={s().plugin} id={props.id} />
        </details>
      </Show>
      <Show when={s().builtin && s().id === "devices"}>
        <Lines
          label="Домены Home Assistant"
          rows={3}
          value={getPath(cfg, `${skillPath(s())}.ha_domains`) ?? s().ha_domains}
          onValue={(v) => setDomains(s(), v)}
        />
      </Show>
    </article>
  );
}

function exportPlugin(id) {
  const manifest = { id, ...snapshot(cfg.plugins[id]) };
  const url = URL.createObjectURL(new Blob([JSON.stringify(manifest, null, 2)], { type: "application/json" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = `${id}.plugin.json`;
  a.click();
  URL.revokeObjectURL(url);
}

function ImportButton(props) {
  let input;
  const pick = (e) => {
    const file = e.currentTarget.files[0];
    e.currentTarget.value = "";
    if (!file) return;
    props.guard(async () => {
      let plugin;
      try {
        plugin = JSON.parse(await file.text());
      } catch {
        throw new Error(`${file.name}: это не JSON`);
      }
      const resp = await api("/api/plugins/check", { config: snapshot(cfg), plugin });
      props.onPreview(await resp.json());
    });
  };
  return (
    <>
      <input ref={input} type="file" accept=".json,application/json" hidden onChange={pick} />
      <button onClick={() => input.click()}>Импорт плагина…</button>
    </>
  );
}

function ScriptImport(props) {
  const imported = () => new Set(all(cfg, "tools").filter((t) => t.kind === "ha_script").map((t) => t.script));
  const [picked, setPicked] = createSignal(props.scripts.map((s) => s.id).filter((id) => imported().has(id)));
  const [skill, setSkill] = createSignal(true);
  const toggle = (id, on) => setPicked((p) => (on ? [...p, id] : p.filter((x) => x !== id)));
  const params = (s) => Object.keys(s.parameters.properties ?? {});
  const add = () =>
    props.guard(async () => {
      const resp = await api("/api/ha/scripts/import", { config: snapshot(cfg), scripts: picked(), skill: skill() });
      const { id, plugin } = await resp.json();
      edit((c) => {
        c.plugins ??= {};
        c.plugins[id] = plugin;
      });
      props.onClose();
    });
  return (
    <div class="card">
      <b>Скрипты Home Assistant</b>
      <Show
        when={props.scripts.length}
        fallback={
          <p class="hint">
            В Home Assistant пока нет скриптов. Создайте скрипт с описанием (description) и полями (fields) — их
            увидит модель.
          </p>
        }
      >
        <p class="hint">
          Отмеченные скрипты станут инструментами плагина «Скрипты Home Assistant»: поля скрипта — параметрами,
          описание — описанием для модели. Уже импортированные обновятся; описание, изменённое здесь, останется вашим.
        </p>
        <For each={props.scripts}>
          {(s) => (
            <div class="row">
              <div class="about">
                <Check label={s.title} value={picked().includes(s.id)} onValue={(on) => toggle(s.id, on)} />
                <span class="hint">
                  <code>script.{s.id}</code> — {s.description}
                </span>
                <span class="hint">Параметры: {params(s).join(", ") || "нет"}</span>
              </div>
              <Show when={imported().has(s.id)}>
                <span class="badge ok">уже есть</span>
              </Show>
            </div>
          )}
        </For>
        <Check label="Добавить в навык «Скрипты Home Assistant»" value={skill()} onValue={setSkill} />
        <p class="hint">
          Скрипт запускается, только если голосу открыт домен script: включён навык «Сцены и скрипты» или в навыке со
          скриптом есть домен script (навык импорта добавляет его сам).
        </p>
      </Show>
      <div class="bar end">
        <button onClick={props.onClose}>{props.scripts.length ? "Отмена" : "Закрыть"}</button>
        <Show when={props.scripts.length}>
          <button class="primary" disabled={!picked().length} onClick={add}>
            Добавить
          </button>
        </Show>
      </div>
    </div>
  );
}

function ImportPreview(props) {
  const p = props.p;
  const list = (obj) => Object.keys(obj ?? {});
  const conns = Object.entries(p.plugin.connections ?? {}).map(
    ([id, c]) => `${id} (${c.type === "mcp" ? "MCP-сервер " : ""}${c.base_url}${c.allow_private ? ", домашняя сеть" : ""}${c.auth ? ", нужен секрет" : ""})`,
  );
  const skills = Object.entries(p.plugin.skills ?? {}).map(([id, s]) => `${s.title} (${id}: ${(s.tools ?? []).join(", ") || "только инструкция"})`);
  const scripts = Object.entries(p.plugin.tools ?? {}).filter(([, t]) => t.implementation?.kind === "rhai");
  const add = () => {
    edit((c) => {
      c.plugins ??= {};
      c.plugins[p.id] = p.plugin;
    });
    props.onClose();
  };
  return (
    <div class="card">
      <b>
        Плагин «{p.plugin.title}» ({p.id}) {p.replaces ? "заменит уже установленный" : "добавит"}:
      </b>
      <dl class="facts">
        <div>
          <dt>Подключения</dt>
          <dd>{conns.join("; ") || "—"}</dd>
        </div>
        <div>
          <dt>Навыки</dt>
          <dd>{skills.join("; ") || "—"}</dd>
        </div>
        <div>
          <dt>Инструменты</dt>
          <dd>{list(p.plugin.tools).join(", ") || "—"}</dd>
        </div>
      </dl>
      <For each={scripts}>
        {([name, t]) => (
          <div class="tryout">
            <b>
              Скрипт инструмента {name} — обращается к: {(t.uses ?? []).join(", ") || "ничему"}
            </b>
            <CodeArea label="Код Rhai, прочитайте его перед добавлением" value={t.implementation.script} readOnly rows={10} />
          </div>
        )}
      </For>
      <p class="hint">
        Плагин проверен stationd. Он попадёт в конфиг после «Сохранить». Секреты подключений в плагин не входят:
        задайте их на странице <a href="#connections">Подключения</a>.
      </p>
      <div class="bar end">
        <button onClick={props.onClose}>Отмена</button>
        <button class="primary" onClick={add}>
          Добавить
        </button>
      </div>
    </div>
  );
}
