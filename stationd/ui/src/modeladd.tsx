import type { JSX } from "@solidjs/web";
import { createEffect, createSignal, For, onSettled, Show } from "solid-js";
import { apiJson, errorBody, errorMessage } from "./api.ts";
import type { ModelSource } from "./combo.tsx";
import { Combo, createModelList, ModelCombo } from "./combo.tsx";
import { CancelButton, ErrorText, focusElement, Modal, say } from "./dialog.tsx";
import { Check, Text } from "./fields.tsx";
import { cfg, models, patch, refresh } from "./state.ts";
import type { Model, Preset, Stage } from "./types.ts";
import { freeId, seconds } from "./util.ts";

const TYPING_PAUSE_MS = 500;
const MIN_KEY = 8;
const TILES = 6;

const TITLES: Record<Stage, string> = { models: "Добавить модель", hearing: "Добавить распознавание", voices: "Добавить голос" };

/** A service to add a model from; `provider` is set when it is already connected. */
type Pick = { preset: Preset; provider?: string; title: string; hint: string };

function ProviderTile(props: { pick: Pick; onPick: (pick: Pick) => void }): JSX.Element {
  return (
    <button type="button" class="tile" autofocus onClick={() => props.onPick(props.pick)}>
      <b>{props.pick.title}</b>
      <span class="hint">{props.pick.hint}</span>
    </button>
  );
}

/** Everything a model can come from: own servers already added, then the services. */
function picks(stage: Stage): Array<Pick> {
  const m = models();
  const fits = m?.presets.filter((p) => p.stages.includes(stage)) ?? [];
  const known = m?.providers ?? [];
  return [
    ...known.flatMap((p): Array<Pick> => {
      const preset = fits.find((x) => x.id === p.preset && x.needs.includes("url"));
      return preset ? [{ preset, provider: p.id, title: p.title, hint: p.url }] : [];
    }),
    ...fits.map((preset): Pick => {
      const have = preset.needs.includes("url")
        ? undefined
        : known.find((p) => p.preset === preset.id && (p.key || preset.needs.length === 0));
      return { preset, provider: have?.id, title: preset.title, hint: have ? "Уже подключён" : preset.hint };
    }),
  ];
}

type ModelAddProps = {
  stage: Stage;
  onClose: () => void;
  /** Takes the new route instead of saving it: the caller has its own list being edited. */
  onRoute?: (provider: string, model: Model) => void;
};

/** Service, key, model, all in one window: three clicks and one paste. */
export function ModelAdd(props: ModelAddProps): JSX.Element {
  const [pick, setPick] = createSignal<Pick | null>(null);
  const tiles = (): Array<Pick> => {
    const all = picks(props.stage);
    if (all.length <= TILES + 2) {
      return all;
    }
    const own = all.filter((p) => p.preset.needs.includes("url"));
    return [...all.filter((p) => !own.includes(p)).slice(0, Math.max(2, TILES - own.length)), ...own];
  };
  const rest = (): Array<Pick> => {
    const shown = tiles();
    return picks(props.stage).filter((p) => !shown.some((t) => t.title === p.title));
  };
  return (
    <Modal title={pick()?.title ?? TITLES[props.stage]} onClose={props.onClose}>
      <Show
        when={pick()}
        fallback={
          <>
            <p class="hint">Чьей моделью пользоваться?</p>
            <div class="tiles">
              <For each={tiles()}>{(p) => <ProviderTile pick={p} onPick={setPick} />}</For>
            </div>
            <Show when={rest().length > 0}>
              <Combo
                label="Другой сервис"
                value=""
                items={rest().map((p) => ({ value: p.title, title: p.title, hint: p.hint }))}
                onValue={(title) => setPick(rest().find((p) => p.title === title) ?? null)}
              />
            </Show>
          </>
        }
        keyed
      >
        {(p) => <Details {...props} pick={p} onBack={() => setPick(null)} />}
      </Show>
    </Modal>
  );
}

function Details(props: ModelAddProps & { pick: Pick; onBack: () => void }): JSX.Element {
  const preset = (): Preset => props.pick.preset;
  const asks = (what: "key" | "url"): boolean => props.pick.provider === undefined && preset().needs.includes(what);
  const [key, setKey] = createSignal("");
  const [url, setUrl] = createSignal("");
  const [chosen, setChosen] = createSignal<Model | null>(null);
  const [first, setFirst] = createSignal(true);
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal("");
  const [field, setField] = createSignal("");
  const [canForce, setCanForce] = createSignal(false);

  const source = (): ModelSource => ({
    ...(props.pick.provider === undefined ? { preset: preset().id } : { provider: props.pick.provider }),
    ...(url().trim() ? { url: url().trim() } : null),
    ...(key().trim() ? { key: key().trim() } : null),
    stage: props.stage,
  });
  const ready = (): boolean => !(asks("key") && key().trim().length < MIN_KEY) && !(asks("url") && !/[^/:\s]{3}/.test(url()));
  const list = createModelList(source);
  // The list loads by itself once there is enough to ask with.
  createEffect(
    () => ready() && JSON.stringify(source()),
    (now) => {
      if (!now) {
        return undefined;
      }
      const timer = setTimeout(() => void list.load(), props.pick.provider === undefined ? TYPING_PAUSE_MS : 0);
      return () => clearTimeout(timer);
    },
  );
  const model = (): Model | undefined =>
    chosen() ??
    list.items().find((m) => m.recommended) ??
    list.items().find((m) => m.id === preset().recommended) ??
    (preset().needs.includes("url") ? list.items()[0] : undefined);
  // Some speech servers have one model and no list of them.
  const modelNeeded = (): boolean => props.stage === "models" || list.items().length > 0;

  const connect = async (m: Model): Promise<void> => {
    let id = props.pick.provider;
    if (id === undefined) {
      const taken = Object.keys(cfg().providers);
      id = freeId(preset().needs.includes("url") ? "server" : preset().id, taken);
      const secret = key().trim();
      await patch(
        {
          providers: {
            [id]: { ...(id === preset().id ? null : { preset: preset().id }), ...(url().trim() ? { url: url().trim() } : null) },
          },
        },
        { secrets: secret ? { [`providers/${id}`]: secret } : {} },
      );
    }
    props.onRoute?.(id, m);
  };
  const save = async (unchecked: boolean): Promise<void> => {
    const m = model() ?? { id: "", name: "", context: null, price_in: null, price_out: null, voices: [], hint: "", recommended: false };
    setBusy(true);
    setError("");
    setField("");
    try {
      if (props.onRoute) {
        await connect(m);
      } else {
        const { stage: _, ...from } = source();
        const done = await apiJson<{ said: string; ms: number }>("/api/models/add", { ...from, model: m, first: first(), unchecked });
        await refresh();
        say({ text: unchecked ? `Модель ${m.name} добавлена без проверки.` : `${m.name} ответила за ${seconds(done.ms)}: «${done.said}»` });
      }
      props.onClose();
    } catch (error) {
      setError(errorMessage(error));
      setField(errorBody(error).field ?? "");
      setCanForce(!errorBody(error).field);
    } finally {
      setBusy(false);
    }
  };
  let form: HTMLFormElement | undefined;
  onSettled(() => focusElement(form?.querySelector("input")));
  const errorAt = (name: string): string | false => (field() === name ? error() : list.field() === name && list.error());

  return (
    <form
      ref={form}
      class="stack"
      onSubmit={(e) => {
        e.preventDefault();
        void save(false);
      }}
    >
      <Show when={asks("url")}>
        <Text label="Адрес сервера" placeholder="192.168.1.10:11434" value={url()} error={errorAt("url")} onValue={setUrl} />
      </Show>
      <Show when={asks("key") || asks("url")}>
        <Text
          label={asks("key") ? "Ключ" : "Ключ, если сервер его просит"}
          type="password"
          value={key()}
          error={errorAt("key")}
          help={
            preset().key_url && (
              <a href={preset().key_url} target="_blank" rel="noreferrer">
                Где взять ключ
              </a>
            )
          }
          onValue={setKey}
        />
      </Show>
      <Show when={ready()}>
        <ModelCombo list={list} value={model()?.id ?? ""} onValue={setChosen} />
      </Show>
      <Show when={props.stage === "models" && !props.onRoute && cfg().models.length > 0}>
        <Check label="Пусть отвечает первой" value={first()} onValue={(on) => void setFirst(on)} />
      </Show>
      <ErrorText error={!["key", "url"].includes(field()) && error()} />
      <div class="bar end">
        <button type="button" class="ghost" onClick={props.onBack}>
          Назад
        </button>
        <span class="grow" />
        <Show when={canForce() && error() && !props.onRoute} fallback={<CancelButton onClick={props.onClose} />}>
          <button type="button" disabled={busy()} onClick={() => void save(true)}>
            Всё равно сохранить
          </button>
        </Show>
        <button type="submit" class="primary" disabled={busy() || !ready() || list.loading() || (modelNeeded() && !model())}>
          {busy() ? "Проверяю…" : "Готово"}
        </button>
      </div>
    </form>
  );
}
