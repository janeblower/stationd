import { createSignal, For, Show, snapshot } from "solid-js";
import { api } from "./api.js";
import { ConnectionDialog } from "./connections.jsx";
import { PluginDialog, SkillDialog, loadScripts } from "./create.jsx";
import { ask, say } from "./dialog.jsx";
import { Check, Lines, Num, Pairs, Pick, Text } from "./fields.jsx";
import { CodeArea, SkillEditor } from "./plugedit.jsx";
import { CopyPackageDialog, builtinExport, download } from "./packagecopy.jsx";
import { ToolDialog } from "./tools.jsx";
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
import { cfg, edit, getPath, providerNames, prune, savedConfig, setPath } from "./state.js";

const skillPath = (s) => `plugins.${s.plugin}.skills.${s.id}`;
const findSkill = (c, id) => all(c, "skills").find((s) => s.id === id);

// A built-in skill is written only while it differs from its default, so
// switching it back leaves no trace in the config. A skill that is off by
// default keeps `enabled` written while it has settings: without it the
// settings alone would read as "on".
function toggle(s, on) {
  edit((c) => {
    if (!s.builtin) return setPath(c, `${skillPath(s)}.enabled`, on);
    const byDefault = !s.off_by_default;
    const hasSettings = Object.keys(getPath(c, `${skillPath(s)}.settings`) ?? {}).length > 0;
    setPath(c, `${skillPath(s)}.enabled`, on === byDefault && !hasSettings ? undefined : on);
    prune(c, skillPath(s));
  });
}

function setSetting(s, name, value) {
  edit((c) => {
    setPath(c, `${skillPath(s)}.settings.${name}`, value);
    prune(c, `${skillPath(s)}.settings`);
    if (s.off_by_default) {
      const has = Object.keys(getPath(c, `${skillPath(s)}.settings`) ?? {}).length > 0;
      setPath(c, `${skillPath(s)}.enabled`, has || s.enabled !== !s.off_by_default ? s.enabled : undefined);
    }
    prune(c, skillPath(s));
  });
}

function setDomains(s, domains) {
  edit((c) => {
    setPath(c, `${skillPath(s)}.ha_domains`, domains);
    prune(c, skillPath(s));
  });
}

const DIALOGS = { connection: ConnectionDialog, tool: ToolDialog, skill: SkillDialog, plugin: PluginDialog, copy: CopyPackageDialog };

export function Skills(props) {
  const [preview, setPreview] = createSignal(null);
  // The creation dialog open on this page: {kind, plugin?}.
  const [dialog, setDialog] = createSignal(null);
  const haConfigured = () => !!cfg.plugins?.home_assistant?.connections?.home_assistant;
  const groups = () => plugins(cfg).map((p) => p.id);
  return (
    <section>
      <div class="bar">
        <p class="hint grow">
          Навык работает, когда он включён и подключения его инструментов на связи. Выключенный навык не тратит токены.
        </p>
        <button onClick={props.refresh}>Обновить</button>
        <button onClick={() => setDialog({ kind: "plugin" })}>Новый пакет</button>
        <ImportButton guard={props.guard} onPreview={setPreview} />
        <Show when={haConfigured()}>
          <button onClick={() => props.guard(loadScripts)}>Импорт скриптов HA</button>
        </Show>
        <button class="primary" onClick={() => setDialog({ kind: "skill" })}>
          Новый навык
        </button>
      </div>
      <Show when={preview()}>
        <ImportPreview p={preview()} onClose={() => setPreview(null)} />
      </Show>
      <Show when={dialog()} keyed>
        {(d) => {
          const Dialog = DIALOGS[d.kind];
          return <Dialog plugin={d.plugin} id={d.id} guard={props.guard} onClose={() => setDialog(null)} />;
        }}
      </Show>
      <For each={groups()}>{(id) => <PluginGroup id={id} onDialog={setDialog} />}</For>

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
  const remove = async () => {
    const yes = await ask({
      title: `Удалить пакет «${p().title}»?`,
      text: "Вместе с ним уйдут его подключения, инструменты и навыки. Удаление вступит в силу после сохранения.",
      action: "Удалить",
    });
    if (!yes) return;
    edit((c) => {
      delete c.plugins[props.id];
      prune(c, "plugins");
    });
  };
  return (
    <Show when={p()}>
      <div class="bar plugin">
        <h3 class="grow">
          {p().title}{" "}
          <span class="badge" title={`Id пакета: ${props.id}`}>
            {p().builtin ? "встроенный" : "свой"}
          </span>
        </h3>
        <Show when={p().builtin}>
          <button class="small" onClick={() => download(`${props.id}.plugin.json`, builtinExport(props.id))}>
            Экспорт
          </button>
          <button class="small" onClick={() => props.onDialog({ kind: "copy", id: props.id })}>
            Создать копию
          </button>
        </Show>
        <Show when={!p().builtin}>
          <button class="small" onClick={() => props.onDialog({ kind: "connection", plugin: props.id })}>
            + Подключение
          </button>
          <button class="small" onClick={() => props.onDialog({ kind: "tool", plugin: props.id })}>
            + Инструмент
          </button>
          <button class="small" onClick={() => props.onDialog({ kind: "skill", plugin: props.id })}>
            + Навык
          </button>
          <button class="small" onClick={() => download(`${props.id}.plugin.json`, { id: props.id, ...snapshot(cfg.plugins[props.id]) })}>
            Экспорт
          </button>
          <button class="small ghost danger" onClick={remove}>
            Удалить…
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
        <Show when={s().offline}>
          <span class="badge">работает без сети</span>
        </Show>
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
      <Show when={s().builtin && s().builtin_settings?.length}>
        <SkillSettings s={s()} />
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

// Settings of the built-in skills; empty fields keep stationd's defaults.
function SkillSettings(props) {
  const s = () => props.s;
  const v = (name) => s().settings?.[name];
  const set = (name) => (value) => setSetting(s(), name, value);
  const has = (name) => s().builtin_settings.includes(name);
  return (
    <div class="settings">
      <Show when={has("todo_entity")}>
        <Text label="Список по умолчанию" placeholder="todo.shopping_list" value={v("todo_entity")} onValue={set("todo_entity")} />
      </Show>
      <Show when={has("sounds")}>
        <Pairs
          label="Свои звуки: название = ссылка (http/https; HLS или MP3 без ICY)"
          rows={3}
          value={v("sounds")}
          onValue={set("sounds")}
        />
      </Show>
      <Show when={has("fallback_model")}>
        <div class="grid">
          <Pick
            label="Запасной поиск: провайдер"
            options={providerNames("llm")}
            value={v("fallback_provider") ?? "openrouter"}
            onValue={set("fallback_provider")}
          />
          <Text
            label="Модель с поиском"
            placeholder="google/gemini-2.5-flash-lite:online"
            value={v("fallback_model")}
            onValue={set("fallback_model")}
          />
        </div>
        <p class="hint">
          Если Tavily недоступен или кончились кредиты, ищет эта модель (у OpenRouter — суффикс :online, около $0.015 за
          запрос). Пусто — модель по умолчанию; пробел — без запасного поиска.
        </p>
      </Show>
      <Show when={has("start")}>
        <div class="grid">
          <Text type="time" label="С" placeholder="23:00" value={v("start") ?? "23:00"} onValue={set("start")} />
          <Text type="time" label="До" placeholder="07:00" value={v("end") ?? "07:00"} onValue={set("end")} />
          <Num label="Громкость не выше (0–10)" placeholder="3" value={v("max_level")} onValue={set("max_level")} />
          <Num label="Голос, % от обычного" placeholder="60" value={v("tts_percent")} onValue={set("tts_percent")} />
        </div>
      </Show>
    </div>
  );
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
      <button onClick={() => input.click()}>Импорт пакета…</button>
    </>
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
    say({ text: `Пакет «${p.plugin.title}» добавлен. Он заработает после сохранения.` });
    props.onClose();
  };
  return (
    <div class="card">
      <b>
        Пакет «{p.plugin.title}» ({p.id}) {p.replaces ? "заменит уже установленный" : "добавит"}:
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
        Пакет проверен stationd. Он попадёт в конфиг после «Сохранить». Секреты подключений в пакет не входят:
        задайте их на странице <a href="#connections">Подключения</a>.
      </p>
      <div class="bar end">
        <button onClick={props.onClose}>Отменить</button>
        <button class="primary" onClick={add}>
          Добавить
        </button>
      </div>
    </div>
  );
}
