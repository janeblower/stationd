import type { JSX } from "@solidjs/web";
import { createSignal, For, onSettled, Show } from "solid-js";
import { apiJson, errorBody, errorMessage } from "./api.ts";
import { createModelList, ModelCombo } from "./combo.tsx";
import { CancelButton, ErrorText, Menu, Modal, say } from "./dialog.tsx";
import { Check, Text } from "./fields.tsx";
import { aliceDot, aliceText } from "./home.tsx";
import { ModelAdd } from "./modeladd.tsx";
import { go, route } from "./nav.ts";
import { applyNow, cfg, guard, loadModels, models, patch } from "./state.ts";
import type { Model, ModelRoute, ModelsResponse, ModelState, Provider } from "./types.ts";
import { money } from "./util.ts";

const POLL_MS = 5000;

const STATES: Record<ModelState, readonly [string, string]> = {
  ok: ["ok", "Работает"],
  resting: ["warn", "Отдыхает после сбоя"],
  bad_key: ["bad", "Ключ не подходит"],
  no_money: ["bad", "Закончились деньги"],
  unknown: ["", "Ещё не спрашивали"],
};

export const providerOf = (id: string): Provider | undefined => models()?.providers.find((p) => p.id === id);
export const providerTitle = (id: string): string => (id === "alice" ? "Алиса" : (providerOf(id)?.title ?? id));

/** `route` with another model: what the old model needed in its requests goes with it. */
export const withModel = (r: ModelRoute, m: Model): ModelRoute => ({
  provider: r.provider,
  model: m.id,
  ...(r.timeout_ms === undefined ? null : { timeout_ms: r.timeout_ms }),
  ...(m.wire === undefined ? null : { wire: m.wire }),
  ...(m.extra === undefined ? null : { extra: m.extra }),
});

const saveModels = (list: Array<ModelRoute>, text: string): Promise<boolean> => applyNow({ models: list }, text);

function ModelCard(props: { route: ModelRoute; index: number }): JSX.Element {
  const list = createModelList(() => ({ provider: props.route.provider, stage: "models" }));
  // The list gives the model its readable name.
  onSettled(() => void (props.route.provider !== "alice" && list.load()));
  const view = (): ModelsResponse["models"][number] | undefined =>
    models()?.models.find((m) => m.provider === props.route.provider && m.model === props.route.model);
  const state = (): ModelState => view()?.state ?? "unknown";
  const name = (): string => list.items().find((m) => m.id === props.route.model)?.name ?? props.route.model;
  const others = (): Array<ModelRoute> => cfg().models.filter((_, i) => i !== props.index);
  const provider = (): Provider | undefined => providerOf(props.route.provider);
  return (
    <li class="card model">
      <span class="qnum">{props.index + 1}</span>
      <div class="grow stack">
        <Show when={props.route.provider !== "alice"} fallback={<b class="big">Алиса</b>}>
          <ModelCombo
            label={props.index === 0 ? "Отвечает первой" : "Запасная модель"}
            list={list}
            value={props.route.model}
            onValue={(m) =>
              m.id !== props.route.model &&
              void saveModels(
                cfg().models.map((r, i) => (i === props.index ? withModel(r, m) : r)),
                `Модель теперь ${m.name}.`,
              )
            }
          />
          <div class="bar facts">
            <span>{providerTitle(props.route.provider)}</span>
            <span class="state">
              <span class={["dot", STATES[state()][0]]} />
              {view()?.text || STATES[state()][1]}
              {state() === "resting" && view()?.rest_s ? `, ещё ${view()?.rest_s} с` : ""}
            </span>
            <Show when={provider()?.balance !== null && provider()}>{(p) => <span>На счёте {money(p().balance)}</span>}</Show>
          </div>
        </Show>
      </div>
      <Menu
        label={`Действия: ${name()}`}
        items={[
          ...(props.index > 0
            ? [{ title: "Сделать главной", run: () => void saveModels([props.route, ...others()], `Первой теперь отвечает ${name()}.`) }]
            : []),
          ...(props.route.provider === "alice" ? [] : [{ title: "Заменить ключ", run: () => go("models", "key", props.route.provider) }]),
          { title: "Убрать", danger: true, run: () => void saveModels(others(), `Модель ${name()} убрана.`) },
        ]}
      />
    </li>
  );
}

const hears = (m: ModelsResponse): string => {
  const first = cfg().hearing[0];
  return m.local.golos ? "сама колонка" : first ? providerTitle(first.provider) : "Алиса";
};
const speaks = (): string => {
  const first = cfg().voices[0];
  return first ? first.name || first.voice || providerTitle(first.provider) : "Алиса";
};

/** Alice has a place of her own in the list, so she is not added at its end. */
const placed = (): boolean => cfg().models.some((r) => r.provider === "alice");

export function ModelsPage(): JSX.Element {
  onSettled(() => {
    void guard(loadModels);
    const timer = setInterval(() => document.hidden || void loadModels().catch(() => {}), POLL_MS);
    return () => clearInterval(timer);
  });
  return (
    <Show when={models()} fallback={<p class="center">Загрузка…</p>}>
      {(m) => (
        <section>
          <div class="head">
            <h1>Модели</h1>
            <a class="button primary" href="#models/add">
              Добавить модель
            </a>
          </div>
          <p class="hint">Колонка спрашивает первую модель. Если та не ответила, спрашивает следующую.</p>
          <ol class="cards">
            <For each={cfg().models} keyed={false}>
              {(r, i) => <ModelCard route={r()} index={i} />}
            </For>
            <Show when={!placed()}>
              <li class="card model">
                <span class="qnum">{cfg().models.length + 1}</span>
                <div class="grow stack">
                  <b class="big">{cfg().models.length > 0 ? "Алиса — запасная" : "Алиса"}</b>
                  <div class="bar facts">
                    <span class="state">
                      <span class={["dot", aliceDot(m().alice.state)]} />
                      {aliceText(m().alice)}
                    </span>
                    <span>Встроена в колонку, ключ не нужен</span>
                  </div>
                  <Show when={cfg().models.length > 0}>
                    <Check
                      label="Если модели не ответили, отправлять фразу Алисе, то есть в Яндекс"
                      value={cfg().alice.enabled}
                      onValue={(on) =>
                        applyNow({ alice: { enabled: on } }, on ? "Алиса снова запасная." : "Фразы в Яндекс больше не уходят.")
                      }
                    />
                  </Show>
                </div>
              </li>
            </Show>
          </ol>
          <p class="hint">
            Слух: {hears(m())} · Голос: {speaks()}. <a href="#more/chains">Настроить</a>
          </p>
          <Show when={route().rest[0] === "add"}>
            <ModelAdd stage="models" onClose={() => go("models")} />
          </Show>
          <Show when={route().rest[0] === "key" && route().rest[1]} keyed>
            {(id) => <KeyDialog provider={id} onClose={() => go("models")} />}
          </Show>
        </section>
      )}
    </Show>
  );
}

/** A new key, and for the user's own server a new address: a saved key is never sent to another address. */
export function KeyDialog(props: { provider: string; onClose: () => void }): JSX.Element {
  const [key, setKey] = createSignal("");
  const [url, setUrl] = createSignal<string | null>(null);
  const [error, setError] = createSignal("");
  const [field, setField] = createSignal("");
  const [busy, setBusy] = createSignal(false);
  const provider = (): Provider | undefined => providerOf(props.provider);
  const own = (): string | undefined => cfg().providers[props.provider]?.url;
  const preset = () => models()?.presets.find((p) => p.id === provider()?.preset);
  const save = async (unchecked: boolean): Promise<void> => {
    setBusy(true);
    setError("");
    setField("");
    try {
      const address = url()?.trim();
      const secret = key().trim();
      if (!unchecked) {
        await apiJson("/api/models/list", {
          provider: props.provider,
          ...(address ? { url: address } : null),
          ...(secret ? { key: secret } : null),
          stage: preset()?.stages[0] ?? "models",
          refresh: true,
        });
      }
      await patch(address ? { providers: { [props.provider]: { url: address } } } : {}, {
        secrets: secret ? { [`providers/${props.provider}`]: secret } : {},
      });
      say({ text: "Сохранено." });
      props.onClose();
    } catch (error) {
      setError(errorMessage(error));
      setField(errorBody(error).field ?? "");
    } finally {
      setBusy(false);
    }
  };
  return (
    <Modal title={`Ключ: ${provider()?.title ?? props.provider}`} class="ask" onClose={props.onClose}>
      <form
        class="stack"
        onSubmit={(e) => {
          e.preventDefault();
          void save(false);
        }}
      >
        <Show when={own() !== undefined}>
          <Text label="Адрес" type="url" value={url() ?? own() ?? ""} error={field() === "url" && error()} onValue={setUrl} />
        </Show>
        <Text
          label="Новый ключ"
          type="password"
          value={key()}
          error={field() === "key" && error()}
          help={
            preset()?.key_url && (
              <a href={preset()?.key_url} target="_blank" rel="noreferrer">
                Где взять ключ
              </a>
            )
          }
          onValue={setKey}
        />
        <ErrorText error={!field() && error()} />
        <div class="bar end">
          <Show when={!field() && error()} fallback={<CancelButton onClick={props.onClose} />}>
            <button type="button" disabled={busy()} onClick={() => void save(true)}>
              Всё равно сохранить
            </button>
          </Show>
          <button type="submit" class="primary" disabled={busy() || !(key().trim() || url()?.trim())}>
            {busy() ? "Проверяю…" : "Готово"}
          </button>
        </div>
      </form>
    </Modal>
  );
}
