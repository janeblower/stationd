import type { JSX } from "@solidjs/web";
import { createSignal, For, Match, Repeat, Show, Switch, onCleanup, onSettled, snapshot } from "solid-js";
import { api, apiJson, errorMessage, parseJson } from "./api.ts";
import { Area, Check, Num, Pick, Text } from "./fields.tsx";
import { href } from "./nav.ts";
import { HaEntity, freshProvider } from "./speechkinds.tsx";
import { aliceName, aliceNative, cfg, edit, kindOf, providerNames, put, voiceNames } from "./state.ts";
import type {
  JsonObject,
  JsonValue,
  LlmRoute,
  ProviderKind,
  SpeechStage,
  StationConfig,
  StatusResponse,
  SttRoute,
  TtsRoute,
  VoicePolicyMode,
} from "./types.ts";

const SAMPLE = "Привет! Я ваша колонка. Чем могу помочь?";
const DAYS: ReadonlyArray<string> = ["Пн", "Вт", "Ср", "Чт", "Пт", "Сб", "Вс"];

// Some providers name a voice by a long hex id: unreadable in a row summary, it stays in the voice field.
const VOICE_ID = /^[0-9a-f]{16,}$/i;

export const POLICY_MODES: Record<VoicePolicyMode, string> = {
  "": "по порядку списка",
  fixed: "один голос",
  random: "случайный на разговор",
  daily: "новый каждый день",
  weekdays: "по дням недели",
};

const POLICY_MODE_KEYS: ReadonlyArray<VoicePolicyMode> = ["", "fixed", "random", "daily", "weekdays"];

export const D = {
  up: "M12 19V5M6 11l6-6 6 6",
  down: "M12 5v14M6 13l6 6 6-6",
  open: "M6 9l6 6 6-6",
  close: "M6 15l6-6 6 6",
  play: "M8 5v14l11-7z",
} as const;

export const Ico = (props: { d: string }): JSX.Element => (
  <svg class="icon" viewBox="0 0 24 24" aria-hidden="true">
    <path d={props.d} />
  </svg>
);

export function move<T>(list: Array<T>, i: number, by: number): void {
  const j = i + by;
  if (j < 0 || j >= list.length) {
    return;
  }
  const a = list[i];
  const b = list[j];
  if (a === undefined || b === undefined) {
    return;
  }
  list[i] = b;
  list[j] = a;
}

/** Up/down buttons for row `i` of `n`; `onMove(by)` swaps it with a neighbour. */
export function MoveButtons(props: { i: number; n: number; onMove: (by: number) => void }): JSX.Element {
  return (
    <>
      <button type="button" class="icon-btn" aria-label="Выше" title="Выше" disabled={props.i === 0} onClick={() => props.onMove(-1)}>
        <Ico d={D.up} />
      </button>
      <button
        type="button"
        class="icon-btn"
        aria-label="Ниже"
        title="Ниже"
        disabled={props.i >= props.n - 1}
        onClick={() => props.onMove(1)}
      >
        <Ico d={D.down} />
      </button>
    </>
  );
}

export const seconds = (ms: number | undefined, dflt: number): string => `${((ms ?? dflt) / 1000).toLocaleString("ru-RU")} с`;

type BaseRoute = { provider: string; model: string };
const kindAt = (r: BaseRoute): ProviderKind => kindOf(cfg.providers?.[r.provider]);
// Wyoming, WebSocket and HTTP engines run without a model name.
const needsModel = (r: BaseRoute): boolean => {
  const k = kindAt(r);
  return k === "openai" || k === "home_assistant";
};
const aliceOff = (r: BaseRoute): boolean => kindAt(r) === "alice" && !cfg.providers?.[r.provider]?.enabled;
const needRoute = (r: BaseRoute): string => {
  if (!r.provider) {
    return "нет провайдера";
  }
  if (aliceOff(r)) {
    return "Алиса выключена";
  }
  return needsModel(r) && !r.model.trim() ? "нет модели" : "";
};
const modelTitle = (r: BaseRoute): readonly [string, string] =>
  r.model || needsModel(r) ? [r.model || "модель не задана", r.provider || "?"] : [r.provider || "?", ""];

type TimedStatus = StatusResponse & { at: number };

// Cooldowns as the running stationd reported them, counted down here between reloads.
const [status, setStatus] = createSignal<TimedStatus | null>(null);
const [now, setNow] = createSignal(Date.now());

async function loadStatus(): Promise<void> {
  try {
    setStatus({ ...(await apiJson<StatusResponse>("/api/status")), at: Date.now() });
  } catch {
    setStatus(null);
  }
}

function cooling(label: string): number {
  const s = status();
  const c = s?.cooldowns?.find((x) => x.route === label);
  const left = c && s ? c.remaining_ms - (now() - s.at) : 0;
  return left > 0 ? Math.ceil(left / 1000) : 0;
}

/** The model field: a Home Assistant entity, or a model name where the kind uses one. */
function Model(props: { stage: SpeechStage; route: BaseRoute; onValue: (value: string) => void }): JSX.Element {
  return (
    <Show
      when={kindAt(props.route) === "home_assistant"}
      fallback={
        <Text
          label="Модель"
          placeholder={needsModel(props.route) ? "" : "необязательно"}
          value={props.route.model}
          onValue={props.onValue}
        />
      }
    >
      <HaEntity stage={props.stage} provider={props.route.provider} value={props.route.model} onValue={props.onValue} />
    </Show>
  );
}

type QueueListMap = {
  stt: SttRoute;
  llm: LlmRoute;
  tts: TtsRoute;
};

type QueueListKey = keyof QueueListMap;
type RouteFieldSetter<T> = <K extends keyof T & string>(k: K) => (v: T[K] | "" | undefined) => void;

type QueueProps<K extends QueueListKey> = {
  list: K;
  heading: string;
  note: string;
  fresh: () => QueueListMap[K];
  /** A route to the Alice provider `provider`. */
  alice: (provider: string) => QueueListMap[K];
  title: (r: QueueListMap[K]) => readonly [string, string];
  label: (r: QueueListMap[K]) => string;
  meta: (r: QueueListMap[K]) => ReadonlyArray<string | false | 0 | undefined>;
  check: (r: QueueListMap[K], index: number) => string;
  onRemove?: (s: StationConfig, r: QueueListMap[K]) => void;
  extra?: (r: QueueListMap[K]) => JSX.Element;
  children: (r: QueueListMap[K], set: RouteFieldSetter<QueueListMap[K]>, index: number) => JSX.Element;
};

function getQueue(s: StationConfig, list: "stt"): Array<SttRoute> | undefined;
function getQueue(s: StationConfig, list: "llm"): Array<LlmRoute> | undefined;
function getQueue(s: StationConfig, list: "tts"): Array<TtsRoute> | undefined;
function getQueue<K extends QueueListKey>(s: StationConfig, list: K): Array<QueueListMap[K]> | undefined;
function getQueue(s: StationConfig, list: QueueListKey): Array<SttRoute> | Array<LlmRoute> | Array<TtsRoute> | undefined {
  switch (list) {
    case "stt":
      return s.stt;
    case "llm":
      return s.llm;
    case "tts":
      return s.tts;
  }
}

function ensureQueue<K extends QueueListKey>(s: StationConfig, list: K): Array<QueueListMap[K]> {
  const existing = getQueue(s, list);
  if (existing) {
    return existing;
  }
  switch (list) {
    case "stt":
      s.stt = [];
      break;
    case "llm":
      s.llm = [];
      break;
    case "tts":
      s.tts = [];
      break;
  }
  return getQueue(s, list) ?? [];
}

/**
 * The ordered fallback list `cfg[list]`: 1 is tried first, the rest are spares.
 * Rows edit the config in place; the save bar keeps the changes.
 */
function Queue<K extends QueueListKey>(props: QueueProps<K>): JSX.Element {
  const [open, setOpen] = createSignal(-1);
  const items = (): Array<QueueListMap[K]> => getQueue(cfg, props.list) ?? [];
  const set =
    (i: number): RouteFieldSetter<QueueListMap[K]> =>
    (k) =>
    (v) =>
      edit((s) => {
        const list = getQueue(s, props.list);
        const item = list?.[i];
        if (!item) {
          return;
        }
        const blank = v === undefined || v === "";
        if (blank && k === "model") {
          // Fields the server requires: clearing one keeps it present, so the row shows its problem instead of the save failing.
          item.model = "";
        } else if (blank && k === "pcm_rate" && "pcm_rate" in item) {
          item.pcm_rate = 0;
        } else {
          put(item, k, v);
        }
      });
  const shift = (i: number, by: number): void => {
    edit((s) => {
      const list = getQueue(s, props.list);
      if (list) {
        move(list, i, by);
      }
    });
    if (open() === i) {
      setOpen(i + by);
    }
  };
  const remove = (i: number): void => {
    edit((s) => {
      const list = getQueue(s, props.list);
      if (!list) {
        return;
      }
      const [r] = list.splice(i, 1);
      if (r) {
        props.onRemove?.(s, r);
      }
    });
    setOpen(-1);
  };
  const add = (): void => {
    // A store read right after the write still returns the old list.
    const n = items().length;
    edit((s) => {
      ensureQueue(s, props.list).push(props.fresh());
    });
    setOpen(n);
  };
  const addAlice = (): void => {
    const n = items().length;
    edit((s) => {
      const name = aliceName() ?? "alice";
      s.providers ??= {};
      const alice = (s.providers[name] ??= freshProvider("alice"));
      alice.enabled = true;
      ensureQueue(s, props.list).push(props.alice(name));
    });
    setOpen(n);
  };
  onSettled(() => {
    void loadStatus();
  });
  const timer = setInterval(() => {
    if (status()?.cooldowns?.length) {
      setNow(Date.now());
    }
  }, 1000);
  onCleanup(() => clearInterval(timer));

  return (
    <section class="card flush">
      <header>
        <h2>{props.heading}</h2>
        <span class="hint">{props.note}</span>
      </header>
      <ol class="queue">
        <For
          each={items()}
          fallback={
            <Show when={aliceNative()} fallback={<li class="empty alert bad">Список пуст: stationd не запустится.</li>}>
              <li class="empty alert warn">Список пуст: Алиса забирает фразу целиком, мимо правил, навыков и других моделей.</li>
            </Show>
          }
        >
          {(r, i) => {
            const main = (): string => props.title(r)[0];
            const sub = (): string => props.title(r)[1];
            const isOpen = (): boolean => open() === i();
            return (
              <li class={{ open: isOpen() }}>
                <div class="li">
                  <span class={["qnum", { first: i() === 0 }]}>{i() + 1}</span>
                  <div class="grow ell">
                    <b>{main()}</b>
                    <Show when={sub()}>
                      <span class="hint"> · {sub()}</span>
                    </Show>
                  </div>
                  <Show when={props.check(r, i())}>
                    <span class="badge bad">{props.check(r, i())}</span>
                  </Show>
                  <Show when={cooling(props.label(r))}>
                    <span class="badge warn">пауза {cooling(props.label(r))} с</span>
                  </Show>
                  <span class="hint meta">{props.meta(r).filter(Boolean).join(" · ")}</span>
                  {props.extra?.(r)}
                  <button
                    type="button"
                    class="icon-btn"
                    aria-expanded={isOpen() ? "true" : "false"}
                    aria-label={isOpen() ? "Свернуть" : `Изменить ${main()}`}
                    onClick={() => setOpen(isOpen() ? -1 : i())}
                  >
                    <Ico d={isOpen() ? D.close : D.open} />
                  </button>
                </div>
                <Show when={isOpen()}>
                  <div class="grid qbody">
                    {props.children(r, set(i()), i())}
                    <Show when={aliceOff(r)}>
                      <p class="bad wide">
                        Провайдер выключен, эта строка пропускается. <a href={href("providers", r.provider)}>Включить Алису</a>
                      </p>
                    </Show>
                    <div class="bar qacts wide">
                      <MoveButtons i={i()} n={items().length} onMove={(by) => shift(i(), by)} />
                      <span class="grow" />
                      <button type="button" class="ghost danger" onClick={() => remove(i())}>
                        Убрать
                      </button>
                    </div>
                  </div>
                </Show>
              </li>
            );
          }}
        </For>
      </ol>
      <footer>
        <button type="button" onClick={add}>
          + Добавить
        </button>
        <Show when={!items().some((r) => kindAt(r) === "alice")}>
          <button type="button" onClick={addAlice}>
            + Алиса
          </button>
        </Show>
      </footer>
    </section>
  );
}

export function Hear(): JSX.Element {
  return (
    <>
      <LocalAsr />
      <Capture />
      <Queue
        list="stt"
        heading="Распознавание по очереди"
        note="если первое не ответило, пробуем следующее"
        fresh={() => ({ provider: providerNames("stt")[0] ?? "", model: "", language: "ru" })}
        alice={(provider) => ({ provider, model: "" })}
        title={modelTitle}
        label={(r) => `stt ${r.provider}/${r.model}`}
        meta={(r) => [r.language ? `язык ${r.language}` : "язык авто", `ждать ${seconds(r.timeout_ms, 4000)}`]}
        check={needRoute}
      >
        {(r, set) => (
          <>
            <Pick label="Провайдер" options={providerNames("stt")} value={r.provider} onValue={set("provider")} />
            <Model stage="stt" route={r} onValue={set("model")} />
            <Text label="Язык" placeholder="авто" value={r.language} onValue={set("language")} />
            <Num label="Ждать, мс" placeholder="4000" value={r.timeout_ms} onValue={set("timeout_ms")} />
          </>
        )}
      </Queue>
    </>
  );
}

export function Models(): JSX.Element {
  return (
    <Queue
      list="llm"
      heading="Модели по очереди"
      note="если первая не ответила, спрашиваем следующую"
      fresh={() => ({ provider: providerNames("llm")[0] ?? "", model: "" })}
      alice={(provider) => ({ provider, model: "alice" })}
      title={(r) => [r.model || "модель не задана", r.provider || "?"]}
      label={(r) => `llm ${r.provider}/${r.model}`}
      meta={(r) => [`ждать ${seconds(r.timeout_ms, 6000)}`, r.max_tokens ? `до ${r.max_tokens} токенов` : false]}
      check={needRoute}
    >
      {(r, set) => (
        <>
          <Pick label="Провайдер" options={providerNames("llm")} value={r.provider} onValue={set("provider")} />
          <Text label="Модель" value={r.model} onValue={set("model")} />
          <Num label="Ждать, мс" placeholder="6000" value={r.timeout_ms} onValue={set("timeout_ms")} />
          <Num label="Ответ до, токенов" value={r.max_tokens} onValue={set("max_tokens")} />
          <Num label="Температура" value={r.temperature} onValue={set("temperature")} />
          <Extra value={r.extra} onValue={set("extra")} />
        </>
      )}
    </Queue>
  );
}

export function Voices(): JSX.Element {
  return (
    <>
      <Queue
        list="tts"
        heading="Голоса по очереди"
        note="если голос не ответил, звучит следующий"
        fresh={() => ({ name: freeVoiceName(), provider: providerNames("tts")[0] ?? "", model: "", voice: "", pcm_rate: 24_000 })}
        alice={(provider) => ({
          name: voiceNames().includes("alice") ? freeVoiceName() : "alice",
          provider,
          model: "",
          voice: "",
          pcm_rate: 24_000,
        })}
        title={(r) => [r.name, [r.provider, r.model, VOICE_ID.test(r.voice ?? "") ? "" : r.voice].filter(Boolean).join(" · ")]}
        label={(r) => `tts ${r.name}`}
        meta={(r) => [`ждать ${seconds(r.timeout_ms, 4000)}`]}
        check={checkVoice}
        onRemove={(s, r) => renameVoice(s, r.name, null)}
        extra={(r) => <PreviewButton route={r} icon />}
      >
        {(r, set, i) => (
          <>
            <VoiceName value={r.name} index={i} />
            <Pick label="Провайдер" options={providerNames("tts")} value={r.provider} onValue={set("provider")} />
            <Model stage="tts" route={r} onValue={set("model")} />
            <Text
              label="Голос"
              placeholder={kindAt(r) === "openai" ? "" : kindAt(r) === "wyoming" ? "по языку; имя#диктор" : "необязательно"}
              value={r.voice}
              onValue={set("voice")}
            />
            <Show when={kindAt(r) !== "openai"}>
              <Text label="Язык" placeholder="ru" value={r.language} onValue={set("language")} />
            </Show>
            <Num label="Частота PCM, Гц" value={r.pcm_rate} onValue={set("pcm_rate")} />
            <Num label="Ждать, мс" placeholder="4000" value={r.timeout_ms} onValue={set("timeout_ms")} />
            <Num label="Скорость" placeholder="1.0" value={r.speed} onValue={set("speed")} />
            <Text label="Перед каждой фразой" placeholder="[whispers]" value={r.prefix} onValue={set("prefix")} />
            <Area label="Манера речи" value={r.instructions} onValue={set("instructions")} />
          </>
        )}
      </Queue>
      <Policy />
      <VoiceTest />
    </>
  );
}

/** The voice name, taken on change and only when unique: the voice policy refers to voices by name. */
function VoiceName(props: { value?: string; index: number }): JSX.Element {
  const [error, setError] = createSignal("");
  const commit = (e: Event & { currentTarget: HTMLInputElement }): void => {
    const v = e.currentTarget.value.trim();
    const problem = !v ? "Укажите имя." : (cfg.tts ?? []).some((o, i) => i !== props.index && o.name === v) ? "Такой голос уже есть." : "";
    setError(problem);
    if (problem || v === props.value) {
      return;
    }
    edit((s) => {
      const target = s.tts?.[props.index];
      if (!target) {
        return;
      }
      const from = target.name;
      target.name = v;
      renameVoice(s, from, v);
    });
  };
  return (
    <label class="f">
      <span>Имя</span>
      <input value={props.value ?? ""} autocomplete="off" aria-invalid={error() ? "true" : undefined} onChange={commit} />
      <Show when={error()}>
        <em class="bad">{error()}</em>
      </Show>
    </label>
  );
}

const setLocalAsr =
  <K extends "log" | "min_score" | "wait_ms">(k: K) =>
  (v: NonNullable<StationConfig["local_asr"]>[K] | undefined): void =>
    edit((s) => {
      if (s.local_asr) {
        put(s.local_asr, k, v);
      }
    });

function LocalAsr(): JSX.Element {
  return (
    <section class="card">
      <div class="bar">
        <div class="grow">
          <h2>Офлайн-распознавание колонки</h2>
          <p class="hint">облако — только если фраза не распознана уверенно</p>
        </div>
        <Check
          label={cfg.local_asr ? "Сначала офлайн" : "Выключено"}
          value={Boolean(cfg.local_asr)}
          onValue={(v) =>
            edit((s) => {
              if (v) {
                s.local_asr = {};
              } else {
                delete s.local_asr;
              }
            })
          }
        />
      </div>
      <Show when={cfg.local_asr}>
        <div class="grid">
          <Text
            class="wide"
            label="Журнал maind"
            placeholder="/data/quasar/daemons_logs/maind.log"
            value={cfg.local_asr?.log}
            onValue={setLocalAsr("log")}
          />
          <Num label="Уверенность от" placeholder="-0.5" value={cfg.local_asr?.min_score} onValue={setLocalAsr("min_score")} />
          <Num label="Ждать фразу, мс" placeholder="150" value={cfg.local_asr?.wait_ms} onValue={setLocalAsr("wait_ms")} />
        </div>
      </Show>
    </section>
  );
}

const setCapture =
  <K extends "dir" | "max_mb">(k: K) =>
  (v: NonNullable<StationConfig["capture"]>[K] | undefined): void =>
    edit((s) => {
      if (s.capture) {
        put(s.capture, k, v);
      }
    });

function Capture(): JSX.Element {
  return (
    <section class="card">
      <div class="bar">
        <div class="grow">
          <h2>Запись фраз для обучения</h2>
          <p class="hint">каждый запрос сохраняется в WAV с текстом распознавания</p>
        </div>
        <Check
          label={cfg.capture ? "Записывать" : "Выключено"}
          value={Boolean(cfg.capture)}
          onValue={(v) =>
            edit((s) => {
              if (v) {
                s.capture = {};
              } else {
                delete s.capture;
              }
            })
          }
        />
      </div>
      <Show when={cfg.capture}>
        <div class="grid">
          <Text class="wide" label="Папка" placeholder="corpus" value={cfg.capture?.dir} onValue={setCapture("dir")} />
          <Num label="Не больше, МБ" placeholder="1024" value={cfg.capture?.max_mb} onValue={setCapture("max_mb")} />
        </div>
      </Show>
    </section>
  );
}

function Extra(props: { value?: JsonObject; onValue: (value: JsonObject | undefined) => void }): JSX.Element {
  const [text, setText] = createSignal(() => (props.value ? JSON.stringify(props.value, null, 1) : ""));
  const [error, setError] = createSignal("");
  const commit = (v: string): void => {
    if (!v.trim()) {
      setError("");
      props.onValue(undefined);
      return;
    }
    try {
      const parsed = parseJson<JsonValue>(v);
      if (typeof parsed !== "object" || Array.isArray(parsed) || parsed === null) {
        throw new Error("нужен объект");
      }
      setError("");
      props.onValue(parsed);
    } catch (error) {
      setError(`Не JSON-объект: ${errorMessage(error)}`);
    }
  };
  return (
    <Area
      label="Доп. поля запроса, JSON"
      placeholder='{"reasoning": {"enabled": false}}'
      value={text()}
      error={error()}
      onValue={setText}
      onCommit={commit}
    />
  );
}

const [sample, setSample] = createSignal(SAMPLE);
const [playing, setPlaying] = createSignal(false);
const [previewError, setPreviewError] = createSignal("");

async function preview(route: TtsRoute): Promise<void> {
  setPlaying(true);
  setPreviewError("");
  try {
    const resp = await api("/api/preview", { route, text: sample() });
    const url = URL.createObjectURL(await resp.blob());
    const audio = new Audio(url);
    audio.onended = () => URL.revokeObjectURL(url);
    await audio.play();
  } catch (error) {
    setPreviewError(`${route.name}: ${errorMessage(error)}`);
  } finally {
    setPlaying(false);
  }
}

function PreviewButton(props: { route: TtsRoute; icon?: boolean }): JSX.Element {
  return (
    <button
      type="button"
      class={props.icon ? "icon-btn" : undefined}
      disabled={playing()}
      aria-label={`Послушать ${props.route.name}`}
      title="Послушать"
      onClick={() => void preview(snapshot(props.route))}
    >
      <Ico d={D.play} />
      <Show when={!props.icon}>Послушать</Show>
    </button>
  );
}

function VoiceTest(): JSX.Element {
  return (
    <section class="card">
      <h2>Послушать</h2>
      <div class="grid">
        <Text class="wide" label="Фраза" value={sample()} onValue={setSample} />
      </div>
      <p class="hint">Кнопка у каждого голоса, с несохранёнными настройками. Ключ нового провайдера сначала сохраните.</p>
      <Show when={previewError()}>
        <p class="alert bad">{previewError()}</p>
      </Show>
    </section>
  );
}

function freeVoiceName(): string {
  const names = new Set(voiceNames());
  let n = names.size + 1;
  while (names.has(`voice${n}`)) {
    n++;
  }
  return `voice${n}`;
}

function checkVoice(r: TtsRoute, index: number): string {
  if (!r.name.trim()) {
    return "нет имени";
  }
  if ((cfg.tts ?? []).some((o, i) => i !== index && o.name === r.name)) {
    return "имя повторяется";
  }
  if (kindAt(r) === "openai" && !r.voice?.trim()) {
    return "нет голоса";
  }
  if (!(r.pcm_rate > 0)) {
    return "частота PCM не задана";
  }
  return needRoute(r);
}

/** Keeps the voice policy pointing at real voices; `to = null` drops `from`. */
function renameVoice(s: StationConfig, from: string, to: string | null): void {
  const p = s.voice_policy;
  if (!p) {
    return;
  }
  const left = (s.tts ?? []).map((r) => r.name);
  const swap = (n: string): string => (n === from ? (to ?? left[0] ?? "") : n);
  if (p.voice !== undefined) {
    p.voice = swap(p.voice);
  }
  if (p.days) {
    p.days = p.days.map(swap);
  }
  if (p.pool) {
    p.pool = p.pool.flatMap((n) => (n !== from ? [n] : to ? [to] : []));
  }
  if (left.length === 0 || p.pool?.length === 0) {
    delete s.voice_policy;
  }
}

const policyMode = (): VoicePolicyMode => cfg.voice_policy?.mode ?? "";

const setPolicyMode = (m: VoicePolicyMode): void =>
  edit((s) => {
    const names = voiceNames();
    const first = names[0] ?? "";
    if (m === "") {
      delete s.voice_policy;
    } else if (m === "fixed") {
      s.voice_policy = { mode: m, voice: first };
    } else if (m === "weekdays") {
      s.voice_policy = { mode: m, days: DAYS.map(() => first) };
    } else {
      s.voice_policy = { mode: m, pool: names };
    }
  });

const togglePolicyPool = (name: string, on: boolean): void =>
  edit((s) => {
    if (!s.voice_policy) {
      return;
    }
    const pool = (s.voice_policy.pool ?? []).filter((n) => n !== name);
    // Keep the pool in list order: the daily rotation follows it.
    s.voice_policy.pool = on ? voiceNames().filter((n) => n === name || pool.includes(n)) : pool;
  });

function Policy(): JSX.Element {
  return (
    <section class="card">
      <div>
        <h2>Какой голос первым</h2>
        <p class="hint">остальные — запасные по очереди</p>
      </div>
      <div class="grid">
        <Pick label="Выбор" options={POLICY_MODE_KEYS} labels={POLICY_MODES} value={policyMode()} onValue={setPolicyMode} />
        <Switch>
          <Match when={policyMode() === "fixed"}>
            <Pick
              label="Голос"
              options={voiceNames()}
              value={cfg.voice_policy?.voice}
              onValue={(v) =>
                edit((s) => {
                  if (s.voice_policy) {
                    s.voice_policy.voice = v;
                  }
                })
              }
            />
          </Match>
          <Match when={policyMode() === "random" || policyMode() === "daily"}>
            <div class="f wide" role="group" aria-label="В ротации">
              <span>В ротации</span>
              <div class="chips">
                <For each={voiceNames()}>
                  {(n) => <Check label={n} value={cfg.voice_policy?.pool?.includes(n)} onValue={(on) => togglePolicyPool(n, on)} />}
                </For>
              </div>
            </div>
          </Match>
          <Match when={policyMode() === "weekdays"}>
            <Repeat count={7}>
              {(d) => (
                <Pick
                  label={DAYS[d] ?? ""}
                  options={voiceNames()}
                  value={cfg.voice_policy?.days?.[d]}
                  onValue={(v) =>
                    edit((s) => {
                      if (s.voice_policy?.days) {
                        s.voice_policy.days[d] = v;
                      }
                    })
                  }
                />
              )}
            </Repeat>
          </Match>
        </Switch>
      </div>
    </section>
  );
}
