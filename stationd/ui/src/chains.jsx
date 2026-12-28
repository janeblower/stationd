import { createSignal, For, Match, Repeat, Show, Switch, onCleanup, onSettled, snapshot } from "solid-js";
import { api } from "./api.js";
import { Area, Check, Num, Pick, Text } from "./fields.jsx";
import { href } from "./nav.js";
import { aliceName, aliceNative, cfg, edit, kindOf, providerNames, put, voiceNames } from "./state.js";
import { freshProvider, HaEntity } from "./speechkinds.jsx";

const SAMPLE = "Привет! Я ваша колонка. Чем могу помочь?";
const DAYS = ["Пн", "Вт", "Ср", "Чт", "Пт", "Сб", "Вс"];
// Fields the server requires: clearing one keeps it present, so the row shows its problem instead of the save failing.
const REQUIRED = { model: "", pcm_rate: 0 };

// Some providers name a voice by a long hex id: unreadable in a row summary, it stays in the voice field.
const VOICE_ID = /^[0-9a-f]{16,}$/i;

export const POLICY_MODES = {
  "": "по порядку списка",
  fixed: "один голос",
  random: "случайный на разговор",
  daily: "новый каждый день",
  weekdays: "по дням недели",
};

export const D = {
  up: "M12 19V5M6 11l6-6 6 6",
  down: "M12 5v14M6 13l6 6 6-6",
  open: "M6 9l6 6 6-6",
  close: "M6 15l6-6 6 6",
  play: "M8 5v14l11-7z",
};
export const Ico = (props) => (
  <svg class="icon" viewBox="0 0 24 24" aria-hidden="true">
    <path d={props.d} />
  </svg>
);

export function move(list, i, by) {
  const j = i + by;
  if (j < 0 || j >= list.length) return;
  [list[i], list[j]] = [list[j], list[i]];
}

/** Up/down buttons for row `i` of `n`; `onMove(by)` swaps it with a neighbour. */
export function MoveButtons(props) {
  return (
    <>
      <button type="button" class="icon-btn" aria-label="Выше" title="Выше" disabled={props.i === 0} onClick={() => props.onMove(-1)}>
        <Ico d={D.up} />
      </button>
      <button type="button" class="icon-btn" aria-label="Ниже" title="Ниже" disabled={props.i >= props.n - 1} onClick={() => props.onMove(1)}>
        <Ico d={D.down} />
      </button>
    </>
  );
}

export const seconds = (ms, dflt) => `${((ms ?? dflt) / 1000).toLocaleString("ru-RU")} с`;
const kindAt = (r) => kindOf(cfg.providers?.[r.provider]);
// Wyoming, WebSocket and HTTP engines run without a model name.
const needsModel = (r) => ["openai", "home_assistant"].includes(kindAt(r));
const aliceOff = (r) => kindAt(r) === "alice" && !cfg.providers[r.provider].enabled;
const needRoute = (r) => (aliceOff(r) ? "Алиса выключена" : !r.provider ? "нет провайдера" : needsModel(r) && !r.model?.trim() ? "нет модели" : "");
const modelTitle = (r) => (r.model || needsModel(r) ? [r.model || "модель не задана", r.provider || "?"] : [r.provider || "?"]);

// Cooldowns as the running stationd reported them, counted down here between reloads.
const [status, setStatus] = createSignal(null);
const [now, setNow] = createSignal(Date.now());
async function loadStatus() {
  try {
    setStatus({ ...(await (await api("/api/status")).json()), at: Date.now() });
  } catch {
    setStatus(null);
  }
}
function cooling(label) {
  const s = status();
  const c = s?.cooldowns?.find((x) => x.route === label);
  const left = c ? c.remaining_ms - (now() - s.at) : 0;
  return left > 0 ? Math.ceil(left / 1000) : 0;
}

/** The model field: a Home Assistant entity, or a model name where the kind uses one. */
function Model(props) {
  return (
    <Show
      when={kindAt(props.route) === "home_assistant"}
      fallback={
        <Text label="Модель" placeholder={needsModel(props.route) ? "" : "необязательно"} value={props.route.model} onValue={props.onValue} />
      }
    >
      <HaEntity stage={props.stage} provider={props.route.provider} value={props.route.model} onValue={props.onValue} />
    </Show>
  );
}

/**
 * The ordered fallback list `cfg[list]`: 1 is tried first, the rest are spares.
 * Rows edit the config in place; the save bar keeps the changes.
 */
function Queue(props) {
  const [open, setOpen] = createSignal(-1);
  const items = () => cfg[props.list] ?? [];
  const set = (i) => (k) => (v) =>
    edit((s) => {
      const blank = v === undefined || v === "";
      if (blank && Object.hasOwn(REQUIRED, k)) s[props.list][i][k] = REQUIRED[k];
      else put(s[props.list][i], k, v);
    });
  const shift = (i, by) => {
    edit((s) => move(s[props.list], i, by));
    if (open() === i) setOpen(i + by);
  };
  const remove = (i) => {
    edit((s) => {
      const [r] = s[props.list].splice(i, 1);
      props.onRemove?.(s, r);
    });
    setOpen(-1);
  };
  const add = () => {
    // A store read right after the write still returns the old list.
    const n = items().length;
    edit((s) => void (s[props.list] ??= []).push(props.fresh()));
    setOpen(n);
  };
  const addAlice = () => {
    const n = items().length;
    edit((s) => {
      const name = aliceName() ?? "alice";
      ((s.providers ??= {})[name] ??= freshProvider("alice")).enabled = true;
      (s[props.list] ??= []).push(props.alice(name));
    });
    setOpen(n);
  };
  onSettled(() => {
    loadStatus();
  });
  const timer = setInterval(() => status()?.cooldowns?.length && setNow(Date.now()), 1000);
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
            const [main, sub] = [() => props.title(r)[0], () => props.title(r)[1]];
            const isOpen = () => open() === i();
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
                    aria-expanded={String(isOpen())}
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
        <button onClick={add}>+ Добавить</button>
        <Show when={!items().some((r) => kindAt(r) === "alice")}>
          <button onClick={addAlice}>+ Алиса</button>
        </Show>
      </footer>
    </section>
  );
}

export function Hear() {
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
        label={(r) => `stt ${r.provider}/${r.model ?? ""}`}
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

export function Models() {
  return (
    <Queue
      list="llm"
      heading="Модели по очереди"
      note="если первая не ответила, спрашиваем следующую"
      fresh={() => ({ provider: providerNames("llm")[0] ?? "", model: "" })}
      alice={(provider) => ({ provider, model: "alice" })}
      title={(r) => [r.model || "модель не задана", r.provider || "?"]}
      label={(r) => `llm ${r.provider}/${r.model ?? ""}`}
      meta={(r) => [`ждать ${seconds(r.timeout_ms, 6000)}`, r.max_tokens && `до ${r.max_tokens} токенов`]}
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

export function Voices() {
  return (
    <>
      <Queue
        list="tts"
        heading="Голоса по очереди"
        note="если голос не ответил, звучит следующий"
        fresh={() => ({ name: freeVoiceName(), provider: providerNames("tts")[0] ?? "", model: "", voice: "", pcm_rate: 24000 })}
        alice={(provider) => ({ name: voiceNames().includes("alice") ? freeVoiceName() : "alice", provider, model: "", voice: "", pcm_rate: 24000 })}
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
function VoiceName(props) {
  const [error, setError] = createSignal("");
  const commit = (e) => {
    const v = e.currentTarget.value.trim();
    const problem = !v ? "Укажите имя." : (cfg.tts ?? []).some((o, i) => i !== props.index && o.name === v) ? "Такой голос уже есть." : "";
    setError(problem);
    if (problem || v === props.value) return;
    edit((s) => {
      const from = s.tts[props.index].name;
      s.tts[props.index].name = v;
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

function LocalAsr() {
  const set = (k) => (v) => edit((s) => void put(s.local_asr, k, v));
  return (
    <section class="card">
      <div class="bar">
        <div class="grow">
          <h2>Офлайн-распознавание колонки</h2>
          <p class="hint">облако — только если фраза не распознана уверенно</p>
        </div>
        <Check
          label={cfg.local_asr ? "Сначала офлайн" : "Выключено"}
          value={!!cfg.local_asr}
          onValue={(v) =>
            edit((s) => {
              if (v) s.local_asr = {};
              else delete s.local_asr;
            })
          }
        />
      </div>
      <Show when={cfg.local_asr}>
        <div class="grid">
          <Text class="wide" label="Журнал maind" placeholder="/data/quasar/daemons_logs/maind.log" value={cfg.local_asr?.log} onValue={set("log")} />
          <Num label="Уверенность от" placeholder="-0.5" value={cfg.local_asr?.min_score} onValue={set("min_score")} />
          <Num label="Ждать фразу, мс" placeholder="150" value={cfg.local_asr?.wait_ms} onValue={set("wait_ms")} />
        </div>
      </Show>
    </section>
  );
}

function Capture() {
  const set = (k) => (v) => edit((s) => void put(s.capture, k, v));
  return (
    <section class="card">
      <div class="bar">
        <div class="grow">
          <h2>Запись фраз для обучения</h2>
          <p class="hint">каждый запрос сохраняется в WAV с текстом распознавания</p>
        </div>
        <Check
          label={cfg.capture ? "Записывать" : "Выключено"}
          value={!!cfg.capture}
          onValue={(v) =>
            edit((s) => {
              if (v) s.capture = {};
              else delete s.capture;
            })
          }
        />
      </div>
      <Show when={cfg.capture}>
        <div class="grid">
          <Text class="wide" label="Папка" placeholder="corpus" value={cfg.capture?.dir} onValue={set("dir")} />
          <Num label="Не больше, МБ" placeholder="1024" value={cfg.capture?.max_mb} onValue={set("max_mb")} />
        </div>
      </Show>
    </section>
  );
}

function Extra(props) {
  const [text, setText] = createSignal(() => (props.value ? JSON.stringify(props.value, null, 1) : ""));
  const [error, setError] = createSignal("");
  const commit = (v) => {
    if (!v.trim()) {
      setError("");
      return props.onValue(undefined);
    }
    try {
      const parsed = JSON.parse(v);
      if (typeof parsed !== "object" || Array.isArray(parsed) || parsed === null) throw new Error("нужен объект");
      setError("");
      props.onValue(parsed);
    } catch (e) {
      setError(`Не JSON-объект: ${e.message}`);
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

async function preview(route) {
  setPlaying(true);
  setPreviewError("");
  try {
    const resp = await api("/api/preview", { route, text: sample() });
    const url = URL.createObjectURL(await resp.blob());
    const audio = new Audio(url);
    audio.onended = () => URL.revokeObjectURL(url);
    await audio.play();
  } catch (e) {
    setPreviewError(`${route.name}: ${e.message}`);
  } finally {
    setPlaying(false);
  }
}

function PreviewButton(props) {
  return (
    <button
      type="button"
      class={props.icon ? "icon-btn" : undefined}
      disabled={playing()}
      aria-label={`Послушать ${props.route.name}`}
      title="Послушать"
      onClick={() => preview(snapshot(props.route))}
    >
      <Ico d={D.play} />
      <Show when={!props.icon}>Послушать</Show>
    </button>
  );
}

function VoiceTest() {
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

function freeVoiceName() {
  const names = new Set(voiceNames());
  let n = names.size + 1;
  while (names.has(`voice${n}`)) n++;
  return `voice${n}`;
}

function checkVoice(r, index) {
  if (!r.name?.trim()) return "нет имени";
  if ((cfg.tts ?? []).some((o, i) => i !== index && o.name === r.name)) return "имя повторяется";
  if (kindAt(r) === "openai" && !r.voice?.trim()) return "нет голоса";
  if (!(r.pcm_rate > 0)) return "частота PCM не задана";
  return needRoute(r);
}

/** Keeps the voice policy pointing at real voices; `to = null` drops `from`. */
function renameVoice(s, from, to) {
  const p = s.voice_policy;
  if (!p) return;
  const left = s.tts.map((r) => r.name);
  const swap = (n) => (n === from ? (to ?? left[0]) : n);
  if (p.voice !== undefined) p.voice = swap(p.voice);
  if (p.days) p.days = p.days.map(swap);
  if (p.pool) p.pool = p.pool.flatMap((n) => (n !== from ? [n] : to ? [to] : []));
  if (!left.length || p.pool?.length === 0) delete s.voice_policy;
}

function Policy() {
  const mode = () => cfg.voice_policy?.mode ?? "";
  const setMode = (m) =>
    edit((s) => {
      const names = voiceNames();
      const first = names[0] ?? "";
      if (m === "") delete s.voice_policy;
      else if (m === "fixed") s.voice_policy = { mode: m, voice: first };
      else if (m === "weekdays") s.voice_policy = { mode: m, days: DAYS.map(() => first) };
      else s.voice_policy = { mode: m, pool: names };
    });
  const togglePool = (name, on) =>
    edit((s) => {
      const pool = s.voice_policy.pool.filter((n) => n !== name);
      // Keep the pool in list order: the daily rotation follows it.
      s.voice_policy.pool = on ? voiceNames().filter((n) => n === name || pool.includes(n)) : pool;
    });
  return (
    <section class="card">
      <div>
        <h2>Какой голос первым</h2>
        <p class="hint">остальные — запасные по очереди</p>
      </div>
      <div class="grid">
        <Pick label="Выбор" options={Object.keys(POLICY_MODES)} labels={POLICY_MODES} value={mode()} onValue={setMode} />
        <Switch>
          <Match when={mode() === "fixed"}>
            <Pick label="Голос" options={voiceNames()} value={cfg.voice_policy?.voice} onValue={(v) => edit((s) => void (s.voice_policy.voice = v))} />
          </Match>
          <Match when={mode() === "random" || mode() === "daily"}>
            <div class="f wide" role="group" aria-label="В ротации">
              <span>В ротации</span>
              <div class="chips">
                <For each={voiceNames()}>
                  {(n) => <Check label={n} value={cfg.voice_policy?.pool?.includes(n)} onValue={(on) => togglePool(n, on)} />}
                </For>
              </div>
            </div>
          </Match>
          <Match when={mode() === "weekdays"}>
            <Repeat count={7}>
              {(d) => (
                <Pick
                  label={DAYS[d]}
                  options={voiceNames()}
                  value={cfg.voice_policy?.days?.[d]}
                  onValue={(v) => edit((s) => void (s.voice_policy.days[d] = v))}
                />
              )}
            </Repeat>
          </Match>
        </Switch>
      </div>
    </section>
  );
}
