import type { JSX } from "@solidjs/web";
import type { Accessor, Setter } from "solid-js";
import { createSignal, createStore, For, onSettled, Show, snapshot } from "solid-js";
import { apiJson } from "./api.ts";
import type { NamedState } from "./dialog.tsx";
import { ErrorText, Modal, TitleId, checkPlugin, createNamed, focusElement, idProblem, say, useAction } from "./dialog.tsx";
import { Check, Pick, Text } from "./fields.tsx";
import { all, plugins } from "./model.ts";
import { SkillFields, storeBind } from "./plugedit.tsx";
import { cfg, edit, setPath } from "./state.ts";
import type {
  GuardFn,
  HaScriptEntry,
  HaScriptsImportResponse,
  HaScriptsResponse,
  PluginConfig,
  PluginView,
  SkillConfig,
  StationConfig,
} from "./types.ts";

const NEW = "__new";

export type PluginChoiceState = {
  fixed: string | undefined;
  users: () => Array<PluginView>;
  pick: Accessor<string>;
  setPick: Setter<string>;
  named: NamedState;
  isNew: () => boolean;
  id: () => string;
  problem: () => string;
  apply: (c: StationConfig) => void;
};

type PluginChoiceOptions = {
  fixed?: string;
  initial?: string;
  fallback?: () => string;
};

const userPlugins = (): Array<PluginView> => plugins(cfg).filter((p) => !p.builtin);
const pluginTitleById = (id: string): string => plugins(cfg).find((p) => p.id === id)?.title ?? id;

/**
 * Which user plugin gets a new item: `fixed`, or one picked from the list, or a
 * new one named right in the form (its title defaults to `fallback()`).
 */
export function createPluginChoice(opts: PluginChoiceOptions = {}): PluginChoiceState {
  const { fixed, initial, fallback } = opts;
  const [pick, setPick] = createSignal(fixed ?? initial ?? userPlugins()[0]?.id ?? NEW);
  const named = createNamed(fallback);
  const isNew = (): boolean => !fixed && pick() === NEW;
  return {
    fixed,
    users: userPlugins,
    pick,
    setPick,
    named,
    isNew,
    id: () => (isNew() ? named.id() : pick()),
    problem: () =>
      isNew()
        ? (!named.shown().trim() ? "Нужно название пакета." : "") ||
          idProblem(
            named.id(),
            plugins(cfg).map((p) => p.id),
          )
        : "",
    apply: (c) => {
      if (isNew()) {
        setPath(c, `plugins.${named.id()}`, { title: named.shown().trim() });
      }
    },
  };
}

export function PluginChoice(props: { choice: PluginChoiceState; showErrors?: boolean }): JSX.Element {
  const ch = props.choice;
  return (
    <div class="grid wide">
      <Show when={!ch.fixed} fallback={<Text label="Пакет" value={pluginTitleById(ch.fixed ?? "")} readOnly onValue={() => {}} />}>
        <Pick
          label="Пакет"
          options={[...ch.users().map((p) => p.id), NEW]}
          labels={{ ...Object.fromEntries(ch.users().map((p) => [p.id, p.title])), [NEW]: "Новый пакет…" }}
          value={ch.pick()}
          onValue={ch.setPick}
        />
        <Show when={ch.isNew()}>
          <TitleId
            named={ch.named}
            label="Название пакета"
            idLabel="Id пакета"
            placeholder={ch.named.shown()}
            error={Boolean(props.showErrors) && ch.problem()}
          />
        </Show>
      </Show>
    </div>
  );
}

type ActionsProps = {
  error?: string | false;
  busy?: boolean;
  disabled?: boolean;
  action?: string;
  onClose: () => void;
};

/** Dialog buttons and the error of the last attempt. */
export function Actions(props: ActionsProps): JSX.Element {
  return (
    <>
      <ErrorText error={props.error} />
      <div class="bar end">
        <span class="grow" />
        <button type="button" onClick={props.onClose}>
          Отменить
        </button>
        <button type="submit" class="primary" disabled={props.busy || props.disabled}>
          {props.busy ? "Проверяю…" : (props.action ?? "Добавить")}
        </button>
      </div>
    </>
  );
}

export function PluginDialog(props: { guard: GuardFn; onClose: () => void }): JSX.Element {
  const name = createNamed();
  const [description, setDescription] = createSignal("");
  const [tried, setTried] = createSignal(false);
  const act = useAction(props.guard);
  const problem = (): string =>
    (!name.title().trim() ? "Нужно название." : "") ||
    idProblem(
      name.id(),
      plugins(cfg).map((p) => p.id),
    );
  const apply = (c: StationConfig): void => {
    const p: PluginConfig = { title: name.title().trim() };
    if (description().trim()) {
      p.description = description().trim();
    }
    c.plugins ??= {};
    c.plugins[name.id()] = p;
  };
  const add = (e: SubmitEvent): void => {
    e.preventDefault();
    setTried(true);
    if (problem()) {
      return;
    }
    void act.run(async () => {
      await checkPlugin(apply, name.id());
      edit(apply);
      say({ text: `Пакет «${name.title().trim()}» создан. Подключения, инструменты и навыки добавляются кнопками в его заголовке.` });
      props.onClose();
    });
  };
  return (
    <Modal title="Новый пакет" onClose={props.onClose}>
      <form class="mform" onSubmit={add}>
        <p class="hint">Пакет — набор подключений, инструментов и навыков, который можно выгрузить в файл и поставить на другую колонку.</p>
        <div class="grid">
          <TitleId named={name} placeholder="Курсы валют" error={tried() && problem()} />
          <Text class="wide" label="Описание" value={description()} onValue={setDescription} />
        </div>
        <Actions error={act.error()} busy={act.busy()} action="Создать" onClose={props.onClose} />
      </form>
    </Modal>
  );
}

export function SkillDialog(props: { plugin?: string; guard: GuardFn; onClose: () => void }): JSX.Element {
  const [draft, setDraft] = createStore<SkillConfig>({});
  const bind = storeBind(draft, setDraft);
  const name = createNamed();
  const choice = createPluginChoice({ fixed: props.plugin, fallback: name.shown });
  const [tried, setTried] = createSignal(false);
  const act = useAction(props.guard);
  const titleError = (): string | false => !name.title().trim() && "Нужно название навыка.";
  const idError = (): string =>
    idProblem(
      name.id(),
      all(cfg, "skills").map((s) => s.id),
    );
  const apply = (c: StationConfig): void => {
    choice.apply(c);
    const s = structuredClone(snapshot(draft));
    const examples = (s.examples ?? []).flatMap((x) => {
      const trimmed = x.trim();
      return trimmed ? [trimmed] : [];
    });
    if (examples.length > 0) {
      s.examples = examples;
    } else {
      delete s.examples;
    }
    c.plugins ??= {};
    const targetPlugin = (c.plugins[choice.id()] ??= {});
    targetPlugin.skills ??= {};
    targetPlugin.skills[name.id()] = { title: name.title().trim(), ...s };
  };
  const add = (e: SubmitEvent): void => {
    e.preventDefault();
    setTried(true);
    if (titleError() || idError() || choice.problem()) {
      return;
    }
    void act.run(async () => {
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
          <Text label="Название" placeholder="Курс валют" value={name.title()} error={tried() && titleError()} onValue={name.setTitle} />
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
const [scriptList, setScriptList] = createSignal<Array<HaScriptEntry> | null>(null);

export async function loadScripts(): Promise<void> {
  setScriptList((await apiJson<HaScriptsResponse>("/api/ha/scripts")).scripts);
}

export function ScriptImportHost(props: { guard: GuardFn }): JSX.Element {
  return (
    <Show when={scriptList()} keyed>
      {(scripts) => <ScriptImport scripts={scripts} guard={props.guard} onClose={() => setScriptList(null)} />}
    </Show>
  );
}

const importedScripts = (): Set<string> =>
  new Set(all(cfg, "tools").flatMap((t) => (t.kind === "ha_script" && t.script ? [t.script] : [])));
const scriptParams = (s: HaScriptEntry): Array<string> => Object.keys(s.parameters.properties ?? {});

function ScriptImport(props: { scripts: Array<HaScriptEntry>; guard: GuardFn; onClose: () => void }): JSX.Element {
  const [picked, setPicked] = createSignal<Array<string>>(props.scripts.flatMap((s) => (importedScripts().has(s.id) ? [s.id] : [])));
  const [skill, setSkill] = createSignal(true);
  const act = useAction(props.guard);
  const toggle = (id: string, on: boolean): void => {
    setPicked((p) => (on ? [...p, id] : p.filter((x) => x !== id)));
  };
  const add = (e: SubmitEvent): void => {
    e.preventDefault();
    void act.run(async () => {
      const { id, plugin } = await apiJson<HaScriptsImportResponse>("/api/ha/scripts/import", {
        config: snapshot(cfg),
        scripts: picked(),
        skill: skill(),
      });
      edit((c) => {
        c.plugins ??= {};
        c.plugins[id] = plugin;
      });
      say({ text: `Скрипты добавлены в пакет «${plugin.title ?? id}». Они заработают после сохранения.` });
      props.onClose();
    });
  };
  return (
    <Modal title="Скрипты Home Assistant" class="wide" onClose={props.onClose}>
      <form class="mform" onSubmit={add}>
        <Show
          when={props.scripts.length > 0}
          fallback={
            <p class="hint">
              В Home Assistant пока нет скриптов. Создайте скрипт с описанием (description) и полями (fields) — их увидит модель.
            </p>
          }
        >
          <p class="hint">
            Отмеченные скрипты станут инструментами пакета «Скрипты Home Assistant»: поля скрипта — параметрами, описание — описанием для
            модели. Уже импортированные обновятся; описание, изменённое здесь, останется вашим.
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
                    <span class="hint">Параметры: {scriptParams(s).join(", ") || "нет"}</span>
                  </span>
                  <Show when={importedScripts().has(s.id)}>
                    <span class="badge ok">уже есть</span>
                  </Show>
                </label>
              )}
            </For>
          </div>
          <Check label="Добавить в навык «Скрипты Home Assistant»" value={skill()} onValue={setSkill} />
          <p class="hint">
            Скрипт запускается, только если голосу открыт домен script: включён навык «Сцены и скрипты» или в навыке со скриптом есть домен
            script (навык импорта добавляет его сам).
          </p>
        </Show>
        <Actions
          error={act.error()}
          busy={act.busy()}
          disabled={props.scripts.length === 0 || picked().length === 0}
          onClose={props.onClose}
        />
      </form>
    </Modal>
  );
}

/** Puts focus on the first field of a step that replaced the one holding focus. */
export const focusFirst = (el: () => HTMLElement | undefined): void => {
  onSettled(() => {
    focusElement(el()?.querySelector("input:not([readonly]), select, textarea, button.pick:not(:disabled)"));
  });
};
