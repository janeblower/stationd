import type { JSX } from "@solidjs/web";
import { createSignal, onSettled, Show } from "solid-js";
import { api, apiJson } from "../api.ts";
import { Combo, createModelList, ModelCombo } from "../combo.tsx";
import { ErrorText, say, useAction } from "../dialog.tsx";
import { Area, Check, JsonField, Num, SaveBar, SortableList, Text } from "../fields.tsx";
import { aliceText } from "../home.tsx";
import { ModelAdd } from "../modeladd.tsx";
import { providerTitle, withModel } from "../models.tsx";
import { cfg, createDraft, guard, loadModels, models, patch } from "../state.ts";
import type { HearingRoute, Model, ModelRoute, Route, Stage, VoiceRoute } from "../types.ts";
import { seconds } from "../util.ts";

const SAMPLE = "Привет! Я ваша колонка. Чем могу помочь?";

type Lists = { models: Array<ModelRoute>; hearing: Array<HearingRoute>; voices: Array<VoiceRoute> };

/** `route` with `key` set, or without it when the value is empty. */
function put<T extends object, K extends keyof T>(route: T, key: K, value: T[K] | "" | undefined): T {
  const { [key]: _, ...rest } = route;
  // oxlint-disable-next-line typescript/no-unsafe-type-assertion
  return (value === undefined || value === "" ? rest : { ...rest, [key]: value }) as T;
}

const nameOf = (r: Route): string => [r.model, providerTitle(r.provider)].filter(Boolean).join(" · ");

function Wait<T extends Route>(props: { route: T; set: (next: T) => void }): JSX.Element {
  return (
    <Num
      label="Ждать ответа, мс"
      placeholder="обычно"
      value={props.route.timeout_ms}
      onValue={(v) => props.set(put(props.route, "timeout_ms", v))}
    />
  );
}

const hasAlice = (list: ReadonlyArray<Route>): boolean => list.some((r) => r.provider === "alice");

/** Alice ends every list she has no place of her own in. */
const last = (list: ReadonlyArray<Route>): string | false => {
  const a = models()?.alice;
  return !hasAlice(list) && `Алиса${a && a.state !== "ok" ? `: ${aliceText(a)}` : ""}`;
};

export function Chains(): JSX.Element {
  const draft = createDraft<Lists>(() => ({ models: cfg().models, hearing: cfg().hearing, voices: cfg().voices }));
  const [adding, setAdding] = createSignal<Stage | null>(null);
  onSettled(() => {
    void guard(loadModels);
  });
  const set = (part: Partial<Lists>): void => draft.set({ ...draft.value(), ...part });
  const added = (provider: string, m: Model): void => {
    const now = draft.value();
    const stage = adding();
    if (stage === "models") {
      set({ models: [...now.models, withModel({ provider, model: "" }, m)] });
    } else if (stage === "hearing") {
      set({ hearing: [...now.hearing, put<HearingRoute, "model">({ provider }, "model", m.id)] });
    } else if (stage === "voices") {
      set({ voices: [...now.voices, put(put<VoiceRoute, "model">({ provider }, "model", m.id), "voice", m.voices[0])] });
    }
  };
  const buttons = (stage: Stage, list: ReadonlyArray<Route>): JSX.Element => (
    <div class="bar">
      <button type="button" onClick={() => setAdding(stage)}>
        Добавить
      </button>
      <Show when={list.length > 0 && !hasAlice(list)}>
        <button
          type="button"
          class="ghost"
          title="Алиса и так последняя; строка нужна, чтобы поставить её раньше"
          onClick={() => set({ [stage]: [...list, { provider: "alice", ...(stage === "models" ? { model: "" } : null) }] })}
        >
          Поставить Алису раньше
        </button>
      </Show>
    </div>
  );
  return (
    <>
      <p class="hint">Колонка идёт по списку сверху вниз, пока кто-нибудь не ответит.</p>
      <section class="card">
        <h2>Слух</h2>
        <Show when={models()?.local.golos}>
          <p class="hint">Первой слушает сама колонка, звук никуда не уходит.</p>
        </Show>
        <SortableList
          items={draft.value().hearing}
          last={last(draft.value().hearing)}
          title={nameOf}
          onChange={(hearing) => set({ hearing })}
          extra={(r) => <Try title="Проверить" run={() => hear(r())} />}
        >
          {(r, save) => (
            <>
              <StageModel stage="hearing" route={r()} onModel={(m) => save(put(r(), "model", m.id))} />
              <Text label="Язык" placeholder="ru" value={r().language} onValue={(v) => save(put(r(), "language", v.trim()))} />
              <Wait route={r()} set={save} />
            </>
          )}
        </SortableList>
        {buttons("hearing", draft.value().hearing)}
      </section>
      <section class="card">
        <h2>Модели</h2>
        <SortableList
          items={draft.value().models}
          last={last(draft.value().models)}
          title={nameOf}
          onChange={(list) => set({ models: list })}
        >
          {(r, save) => (
            <>
              <StageModel stage="models" route={r()} onModel={(m) => save(withModel(r(), m))} />
              <Wait route={r()} set={save} />
              <JsonField label="Добавить к запросу, JSON" value={r().extra} onValue={(v) => save(put(r(), "extra", v))} />
            </>
          )}
        </SortableList>
        {buttons("models", draft.value().models)}
      </section>
      <section class="card">
        <h2>Голос</h2>
        <SortableList
          items={draft.value().voices}
          last={last(draft.value().voices)}
          title={(r) => r.name || [r.voice, nameOf(r)].filter(Boolean).join(" · ")}
          onChange={(voices) => set({ voices })}
          extra={(r) => <Try title="Послушать" run={() => listen(r())} />}
        >
          {(r, save) => <VoiceForm route={r()} set={save} />}
        </SortableList>
        {buttons("voices", draft.value().voices)}
      </section>
      <SaveBar draft={draft} onSave={() => patch({ ...draft.value() })} />
      <Show when={adding()} keyed>
        {(stage) => <ModelAdd stage={stage} onRoute={added} onClose={() => setAdding(null)} />}
      </Show>
    </>
  );
}

function StageModel(props: { stage: Stage; route: Route; onModel: (m: Model) => void }): JSX.Element {
  const list = createModelList(() => ({ provider: props.route.provider, stage: props.stage }));
  return (
    <Show when={props.route.provider !== "alice"}>
      <ModelCombo list={list} value={props.route.model ?? ""} onValue={props.onModel} />
    </Show>
  );
}

function VoiceForm(props: { route: VoiceRoute; set: (next: VoiceRoute) => void }): JSX.Element {
  const r = (): VoiceRoute => props.route;
  const list = createModelList(() => ({ provider: r().provider, stage: "voices" }));
  const voices = (): Array<string> => list.items().find((m) => m.id === r().model)?.voices ?? [];
  const save = <K extends keyof VoiceRoute>(key: K, value: VoiceRoute[K] | "" | undefined): void => props.set(put(r(), key, value));
  return (
    <>
      <Show when={r().provider !== "alice"}>
        <ModelCombo list={list} value={r().model ?? ""} onValue={(m) => props.set(put(put(r(), "model", m.id), "voice", m.voices[0]))} />
      </Show>
      <Combo
        label="Голос"
        free
        value={r().voice ?? ""}
        items={voices().map((v) => ({ value: v, title: v }))}
        loading={list.loading()}
        onOpen={() => void list.load()}
        onValue={(v) => save("voice", v)}
      />
      <Text label="Название для списка" value={r().name} onValue={(v) => save("name", v)} />
      <Num label="Скорость" placeholder="1" value={r().speed} onValue={(v) => save("speed", v)} />
      <Num label="Частота звука, Гц" placeholder="24000" value={r().rate} onValue={(v) => save("rate", v)} />
      <Text label="Язык" placeholder="ru" value={r().language} onValue={(v) => save("language", v.trim())} />
      <Text label="Перед каждой фразой" value={r().prefix} onValue={(v) => save("prefix", v)} />
      <Wait route={r()} set={props.set} />
      <Check class="wide" label="Этим голосом говорить шёпотом" value={r().whisper} onValue={(on) => save("whisper", on || undefined)} />
      <Area label="Манера речи" rows={2} value={r().instructions} onValue={(v) => save("instructions", v)} />
    </>
  );
}

/** A button that tries a route, with its error beside it. */
function Try(props: { title: string; run: () => Promise<void> }): JSX.Element {
  const { busy, run, error } = useAction();
  return (
    <>
      <ErrorText error={error()} />
      <button type="button" class="small" disabled={busy()} onClick={() => void run(props.run)}>
        {busy() ? "Жду…" : props.title}
      </button>
    </>
  );
}

const hear = async (route: HearingRoute): Promise<void> => {
  const r = await apiJson<{ text: string; expected: string; ms: number }>("/api/speech/check", { route });
  say({ text: `Услышано за ${seconds(r.ms)}: «${r.text}». Было сказано: «${r.expected}».` });
};

const listen = async (route: VoiceRoute): Promise<void> => {
  const url = URL.createObjectURL(await (await api("/api/speech/preview", { route, text: SAMPLE })).blob());
  const audio = new Audio(url);
  audio.addEventListener("ended", () => URL.revokeObjectURL(url));
  await audio.play();
};
