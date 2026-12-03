import { createSignal, createStore, For, onSettled, Show, snapshot } from "solid-js";
import { api } from "./api.js";
import { ErrorText, Modal, TitleId, checkPlugin, createNamed, idProblem, say, useAction } from "./dialog.jsx";
import { Check, Pick, Text } from "./fields.jsx";
import { all, plugins } from "./model.js";
import { SkillFields, storeBind } from "./plugedit.jsx";
import { cfg, edit, setPath } from "./state.js";

const NEW = "__new";

/**
 * Which user plugin gets a new item: `fixed`, or one picked from the list, or a
 * new one named right in the form (its title defaults to `fallback()`).
 */
export function createPluginChoice({ fixed, initial, fallback } = {}) {
  const users = () => plugins(cfg).filter((p) => !p.builtin);
  const [pick, setPick] = createSignal(fixed ?? initial ?? users()[0]?.id ?? NEW);
  const named = createNamed(fallback);
  const isNew = () => !fixed && pick() === NEW;
  return {
    fixed,
    users,
    pick,
    setPick,
    named,
    isNew,
    id: () => (isNew() ? named.id() : pick()),
    problem: () =>
      isNew()
        ? (!named.shown().trim() && "Нужно название плагина.") || idProblem(named.id(), plugins(cfg).map((p) => p.id))
        : "",
    apply: (c) => {
      if (isNew()) setPath(c, `plugins.${named.id()}`, { title: named.shown().trim() });
    },
  };
}

export function PluginChoice(props) {
  const ch = props.choice;
  const title = (id) => plugins(cfg).find((p) => p.id === id)?.title ?? id;
  return (
    <div class="grid wide">
      <Show
        when={!ch.fixed}
        fallback={<Text label="Плагин" value={title(ch.fixed)} readOnly onValue={() => {}} />}
      >
        <Pick
          label="Плагин"
          options={[...ch.users().map((p) => p.id), NEW]}
          labels={{ ...Object.fromEntries(ch.users().map((p) => [p.id, p.title])), [NEW]: "Новый плагин…" }}
          value={ch.pick()}
          onValue={ch.setPick}
        />
        <Show when={ch.isNew()}>
          <TitleId
            named={ch.named}
            label="Название плагина"
            idLabel="Id плагина"
            placeholder={ch.named.shown()}
            error={props.showErrors && ch.problem()}
          />
        </Show>
      </Show>
    </div>
  );
}

/** Dialog buttons and the error of the last attempt. */
export function Actions(props) {
  return (
    <>
      <ErrorText error={props.error} />
      <div class="bar end">
        <span class="grow" />
        <button type="button" onClick={props.onClose}>
          Отмена
        </button>
        <button class="primary" disabled={props.busy || props.disabled}>
          {props.busy ? "Проверяю…" : (props.action ?? "Добавить")}
        </button>
      </div>
    </>
  );
}

export function PluginDialog(props) {
  const name = createNamed();
  const [description, setDescription] = createSignal("");
  const [tried, setTried] = createSignal(false);
  const act = useAction(props.guard);
  const problem = () => (!name.title().trim() && "Нужно название.") || idProblem(name.id(), plugins(cfg).map((p) => p.id));
  const apply = (c) => {
    const p = { title: name.title().trim() };
    if (description().trim()) p.description = description().trim();
    setPath(c, `plugins.${name.id()}`, p);
  };
  const add = (e) => {
    e.preventDefault();
    setTried(true);
    if (problem()) return;
    act.run(async () => {
      await checkPlugin(apply, name.id());
      edit(apply);
      say({ text: `Плагин «${name.title().trim()}» создан. Подключения, инструменты и навыки добавляются кнопками в его заголовке.` });
      props.onClose();
    });
  };
  return (
    <Modal title="Новый плагин" onClose={props.onClose}>
      <form class="mform" onSubmit={add}>
        <p class="hint">
          Плагин — набор подключений, инструментов и навыков, который можно выгрузить в файл и поставить на другую
          колонку.
        </p>
        <div class="grid">
          <TitleId named={name} placeholder="Курсы валют" error={tried() && problem()} />
          <Text class="wide" label="Описание" value={description()} onValue={setDescription} />
        </div>
        <Actions error={act.error()} busy={act.busy()} action="Создать" onClose={props.onClose} />
      </form>
    </Modal>
  );
}

export function SkillDialog(props) {
  const [draft, setDraft] = createStore({});
  const bind = storeBind(draft, setDraft);
  const name = createNamed();
  const choice = createPluginChoice({ fixed: props.plugin, fallback: name.shown });
  const [tried, setTried] = createSignal(false);
  const act = useAction(props.guard);
  const titleError = () => !name.title().trim() && "Нужно название навыка.";
  const idError = () => idProblem(name.id(), all(cfg, "skills").map((s) => s.id));
  const apply = (c) => {
    choice.apply(c);
    const s = structuredClone(snapshot(draft));
    const examples = (s.examples ?? []).map((x) => x.trim()).filter(Boolean);
    if (examples.length) s.examples = examples;
    else delete s.examples;
    setPath(c, `plugins.${choice.id()}.skills.${name.id()}`, { title: name.title().trim(), ...s });
  };
  const add = (e) => {
    e.preventDefault();
    setTried(true);
    if (titleError() || idError() || choice.problem()) return;
    act.run(async () => {
      await checkPlugin(apply, choice.id());
      edit(apply);
      say({ text: `Навык «${name.title().trim()}» добавлен. Он заработает после сохранения.` });
      props.onClose();
    });
  };
  return (
    <Modal title="Новый навык" class="wide" onClose={props.onClose}>
      <form class="mform" onSubmit={add}>
        <div class="grid">
          <Text
            label="Название"
            placeholder="Курс валют"
            value={name.title()}
            error={tried() && titleError()}
            onValue={name.setTitle}
          />
          <Text label="Id (латиница)" value={name.id()} error={tried() && idError()} onValue={(v) => name.setId(v.trim())} />
          <PluginChoice choice={choice} showErrors={tried()} />
        </div>
        <SkillFields bind={bind} />
        <Actions error={act.error()} busy={act.busy()} onClose={props.onClose} />
      </form>
    </Modal>
  );
}

// HA scripts listed for import; the dialog is shown while this is set.
const [scriptList, setScriptList] = createSignal(null);

export async function loadScripts() {
  setScriptList((await (await api("/api/ha/scripts")).json()).scripts);
}

export function ScriptImportHost(props) {
  return (
    <Show when={scriptList()} keyed>
      {(scripts) => <ScriptImport scripts={scripts} guard={props.guard} onClose={() => setScriptList(null)} />}
    </Show>
  );
}

function ScriptImport(props) {
  const imported = () => new Set(all(cfg, "tools").filter((t) => t.kind === "ha_script").map((t) => t.script));
  const [picked, setPicked] = createSignal(props.scripts.map((s) => s.id).filter((id) => imported().has(id)));
  const [skill, setSkill] = createSignal(true);
  const act = useAction(props.guard);
  const toggle = (id, on) => setPicked((p) => (on ? [...p, id] : p.filter((x) => x !== id)));
  const params = (s) => Object.keys(s.parameters.properties ?? {});
  const add = (e) => {
    e.preventDefault();
    act.run(async () => {
      const resp = await api("/api/ha/scripts/import", { config: snapshot(cfg), scripts: picked(), skill: skill() });
      const { id, plugin } = await resp.json();
      edit((c) => {
        c.plugins ??= {};
        c.plugins[id] = plugin;
      });
      say({ text: `Скрипты добавлены в плагин «${plugin.title ?? id}». Они заработают после сохранения.` });
      props.onClose();
    });
  };
  return (
    <Modal title="Скрипты Home Assistant" class="wide" onClose={props.onClose}>
      <form class="mform" onSubmit={add}>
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
            описание — описанием для модели. Уже импортированные обновятся; описание, изменённое здесь, останется
            вашим.
          </p>
          <div class="picklist">
            <For each={props.scripts}>
              {(s) => (
                <label class="pickrow">
                  <input type="checkbox" checked={picked().includes(s.id)} onChange={(e) => toggle(s.id, e.currentTarget.checked)} />
                  <span class="about grow">
                    <b>{s.title}</b>
                    <span class="hint">
                      <code>script.{s.id}</code> — {s.description}
                    </span>
                    <span class="hint">Параметры: {params(s).join(", ") || "нет"}</span>
                  </span>
                  <Show when={imported().has(s.id)}>
                    <span class="badge ok">уже есть</span>
                  </Show>
                </label>
              )}
            </For>
          </div>
          <Check label="Добавить в навык «Скрипты Home Assistant»" value={skill()} onValue={setSkill} />
          <p class="hint">
            Скрипт запускается, только если голосу открыт домен script: включён навык «Сцены и скрипты» или в навыке со
            скриптом есть домен script (навык импорта добавляет его сам).
          </p>
        </Show>
        <Actions
          error={act.error()}
          busy={act.busy()}
          disabled={!props.scripts.length || !picked().length}
          onClose={props.onClose}
        />
      </form>
    </Modal>
  );
}

/** Puts focus on the first field of a step that replaced the one holding focus. */
export const focusFirst = (el) =>
  onSettled(() => el()?.querySelector("input:not([readonly]), select, textarea, button.pick:not(:disabled)")?.focus());
