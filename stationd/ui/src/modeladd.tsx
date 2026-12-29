import type { JSX } from "@solidjs/web";
import { createEffect, createSignal, For, onSettled, Show } from "solid-js";
import { apiJson } from "./api.ts";
import type { ModelSource } from "./combo.tsx";
import { bare, Combo, createModelList, ModelCombo } from "./combo.tsx";
import { ErrorText, Modal, say, useAction } from "./dialog.tsx";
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

/** Everything a model can come from: own servers already added, then the services. */
function picks(stage: Stage): Array<Pick> {
  const m = models();
  const fits = m?.presets.filter((p) => p.stages.includes(stage)) ?? [];
  const known = m?.providers ?? [];
  return [
    ...known.flatMap((p): Array<Pick> => {
      const preset = fits.find((x) => x.id === p.preset && x.needs.includes("url"));
      return preset ? [{ preset, provider: p.id, title: p.title, hint: "Уже подключён" }] : [];
    }),
    ...fits.map((preset): Pick => {
      const have = preset.needs.includes("url")
        ? undefined
        : known.find((p) => p.preset === preset.id && (p.key || preset.needs.length === 0));
      return { preset, provider: have?.id, title: preset.title, hint: have ? "Уже подключён" : preset.hint };
    }),
  ];
}

/** A field for the key of a service, with the way to one. */
export const KeyText = (props: {
  label: string;
  preset: Preset | undefined;
  value: string;
  error: string | false;
  onValue: (key: string) => void;
}): JSX.Element => (
  <Text
    label={props.label}
    type="password"
    value={props.value}
    error={props.error}
    help={
      props.preset?.key_url && (
        <a href={props.preset.key_url} target="_blank" rel="noreferrer">
          Где взять ключ
        </a>
      )
    }
    onValue={props.onValue}
  />
);

type ModelAddProps = {
  stage: Stage;
  onClose: () => void;
  /** Takes the new route instead of saving it: the caller has its own list being edited. */
  onRoute?: (provider: string, model: Model) => void;
};

/** Service, key, model, all in one window: three clicks and one paste. */
export function ModelAdd(props: ModelAddProps): JSX.Element {
  const [pick, setPick] = createSignal<Pick | null>(null);
  // Own servers stay in sight; of the clouds, the first ones, unless all fit.
  const split = (): readonly [Array<Pick>, Array<Pick>] => {
    const all = picks(props.stage);
    const own = all.filter((p) => p.preset.needs.includes("url"));
    const clouds = all.filter((p) => !own.includes(p));
    const room = all.length <= TILES + 2 ? all.length : Math.max(2, TILES - own.length);
    return [[...clouds.slice(0, room), ...own], clouds.slice(room)];
  };
  const rest = (): Array<Pick> => split()[1];
  return (
    <Modal title={pick()?.title ?? TITLES[props.stage]} onClose={props.onClose}>
      <Show
        when={pick()}
        fallback={
          <>
            <p class="hint">Чьей моделью пользоваться? Ключ выдаёт сайт сервиса, у своего сервера он обычно не нужен.</p>
            <div class="tiles">
              <For each={split()[0]}>
                {(p) => (
                  <button type="button" class="tile" autofocus onClick={() => setPick(p)}>
                    <b>{p.title}</b>
                    <span class="hint">{p.hint}</span>
                  </button>
                )}
              </For>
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
  const { busy, error, field, run } = useAction();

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
  const save = (unchecked: boolean): Promise<void> =>
    run(async () => {
      const m = model() ?? bare("");
      if (props.onRoute) {
        await connect(m);
      } else {
        const { stage: _, ...from } = source();
        const done = await apiJson<{ said: string; ms: number }>("/api/models/add", { ...from, model: m, first: first(), unchecked });
        await refresh();
        say({ text: unchecked ? `Модель ${m.name} добавлена без проверки.` : `${m.name} ответила за ${seconds(done.ms)}: «${done.said}»` });
      }
      props.onClose();
    });
  let form: HTMLFormElement | undefined;
  onSettled(() => form?.querySelector("input")?.focus());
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
        <KeyText
          label={asks("key") ? "Ключ" : "Ключ, если сервер его просит"}
          preset={preset()}
          value={key()}
          error={errorAt("key")}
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
        <Show when={error() && field() !== "key" && !props.onRoute}>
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
