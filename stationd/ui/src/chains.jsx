import { createSignal, createStore, For, Match, Repeat, Show, Switch, snapshot } from "solid-js";
import { api } from "./api.js";
import { Modal, ask } from "./dialog.jsx";
import { Area, Check, Num, Pick, Text } from "./fields.jsx";
import { cfg, edit, kindOf, providerNames, put, voiceNames } from "./state.js";
import { HaEntity } from "./speechkinds.jsx";
import { ChainsGraph, GraphLegend, loadStatus } from "./chainsgraph.jsx";

const SAMPLE = "Привет! Я ваша колонка. Чем могу помочь?";
const DAYS = ["Пн", "Вт", "Ср", "Чт", "Пт", "Сб", "Вс"];
export const POLICY_MODES = {
  "": "по порядку списка",
  fixed: "один голос",
  random: "случайный на разговор",
  daily: "новый каждый день",
  weekdays: "по дням недели",
};

const ms = (v, dflt) => `таймаут ${v ?? dflt} мс`;
const kindAt = (r) => kindOf(cfg.providers?.[r.provider]);
// Wyoming, WebSocket and HTTP engines run without a model name.
const needsModel = (r) => ["openai", "home_assistant"].includes(kindAt(r));
const routeTitle = (r) =>
  r.model || needsModel(r) ? `${r.provider || "?"} · ${r.model || "модель не задана"}` : r.provider || "?";
const needRoute = (r) =>
  !r.provider ? "Выберите провайдера." : needsModel(r) && !r.model?.trim() ? "Укажите модель." : "";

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

// One route dialog at a time, opened from a list or from the graph.
const [editing, setEditing] = createSignal(null);
const openRoute = (list, index) => setEditing({ list, index, route: snapshot(cfg[list][index]) });

export function Chains(props) {
  return (
    <section>
      <div class="card flush">
        <header>
          <h2>Схема цепочек</h2>
          <span class="grow" />
          <button class="small" onClick={() => props.guard(loadStatus)}>
            Обновить состояние
          </button>
        </header>
        <ChainsGraph onOpen={openRoute} />
        <GraphLegend />
      </div>
      <p class="hint">
        В каждой цепочке сначала пробуется первый маршрут. Следующий — если предыдущий не ответил вовремя или
        ответил ошибкой. Правки собираются в общий список и применяются кнопкой «Сохранить» внизу.
      </p>

      <h2>Распознавание речи</h2>
      <LocalAsr />
      <Chain
        list="stt"
        noun="маршрут распознавания"
        fresh={() => ({ provider: providerNames("stt")[0] ?? "", model: "", language: "ru" })}
        title={routeTitle}
        summary={(r) => [r.language ? `язык ${r.language}` : "язык авто", ms(r.timeout_ms, 4000)]}
        check={needRoute}
      >
        {(r, set) => (
          <>
            <Pick label="Провайдер" options={providerNames("stt")} value={r.provider} onValue={set("provider")} />
            <Model stage="stt" route={r} onValue={set("model")} />
            <Text label="Язык" placeholder="авто" value={r.language} onValue={set("language")} />
            <Num label="Таймаут, мс" placeholder="4000" value={r.timeout_ms} onValue={set("timeout_ms")} />
          </>
        )}
      </Chain>

      <h2>Языковые модели</h2>
      <Chain
        list="llm"
        noun="модель"
        fresh={() => ({ provider: providerNames("llm")[0] ?? "", model: "" })}
        title={routeTitle}
        summary={(r) => [
          ms(r.timeout_ms, 6000),
          r.max_tokens && `max_tokens ${r.max_tokens}`,
          r.temperature !== undefined && `temperature ${r.temperature}`,
          r.extra && Object.keys(r.extra).length && "доп. поля",
        ]}
        check={needRoute}
      >
        {(r, set) => (
          <>
            <Pick label="Провайдер" options={providerNames("llm")} value={r.provider} onValue={set("provider")} />
            <Text label="Модель" value={r.model} onValue={set("model")} />
            <Num label="Таймаут, мс" placeholder="6000" value={r.timeout_ms} onValue={set("timeout_ms")} />
            <Num label="max_tokens" value={r.max_tokens} onValue={set("max_tokens")} />
            <Num label="temperature" value={r.temperature} onValue={set("temperature")} />
            <Extra value={r.extra} onValue={set("extra")} />
          </>
        )}
      </Chain>

      <h2>Синтез речи</h2>
      <VoiceTest />
      <Chain
        list="tts"
        noun="голос"
        fresh={() => ({
          name: freeVoiceName(),
          provider: providerNames("tts")[0] ?? "",
          model: "",
          voice: "",
          pcm_rate: 24000,
        })}
        title={(r) => r.name}
        summary={(r) => [[r.provider, r.model].filter(Boolean).join(" · "), r.voice && `голос ${r.voice}`, ms(r.timeout_ms, 4000)]}
        check={checkVoice}
        onApply={(s, before, after) => before && before.name !== after.name && renameVoice(s, before.name, after.name)}
        onRemove={(s, r) => renameVoice(s, r.name, null)}
        extra={(r) => <PreviewButton route={r} />}
      >
        {(r, set) => (
          <>
            <Text label="Имя" value={r.name} onValue={set("name")} />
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
            <Num label="Таймаут, мс" placeholder="4000" value={r.timeout_ms} onValue={set("timeout_ms")} />
            <Num label="Скорость" placeholder="1.0" value={r.speed} onValue={set("speed")} />
            <Area label="Указания по манере речи" value={r.instructions} onValue={set("instructions")} />
            <Text
              label="Перед каждой фразой"
              placeholder="[whispers]"
              value={r.prefix}
              onValue={set("prefix")}
            />
          </>
        )}
      </Chain>
      <Policy />
    </section>
  );
}

/**
 * An ordered fallback chain `cfg[list]`. Rows only summarize; a route is
 * changed in a dialog on a copy and lands in the config on "Готово".
 */
function Chain(props) {
  const items = () => cfg[props.list] ?? [];
  return (
    <>
      <ol class="chain">
        <For each={items()} fallback={<li class="empty">Цепочка пуста: stationd не запустится без хотя бы одного маршрута.</li>}>
          {(r, i) => (
            <li>
              <span class="order">{i() + 1}</span>
              <div class="grow">
                <b>{props.title(r)}</b>
                <span class="hint">{props.summary(r).filter(Boolean).join(" · ")}</span>
              </div>
              {props.extra?.(r)}
              <button class="small" onClick={() => openRoute(props.list, i())}>Изменить</button>
            </li>
          )}
        </For>
      </ol>
      <button class="add" onClick={() => setEditing({ list: props.list, index: -1, route: props.fresh() })}>
        + Добавить {props.noun}
      </button>
      <Show when={editing()?.list === props.list && editing()} keyed>
        {(e) => <RouteDialog {...props} index={e.index} route={e.route} onClose={() => setEditing(null)} />}
      </Show>
    </>
  );
}

function RouteDialog(props) {
  const [draft, setDraft] = createStore(structuredClone(props.route));
  const [error, setError] = createSignal("");
  const items = () => cfg[props.list] ?? [];
  const isNew = props.index < 0;
  const next = props.index + 1;
  const [before, setBefore] = createSignal(isNew || next >= items().length ? "end" : String(next));
  const set = (k) => (v) => setDraft((d) => void put(d, k, v));

  const apply = (e) => {
    e.preventDefault();
    const route = structuredClone(snapshot(draft));
    const problem = props.check(route, props.index);
    if (problem) return setError(problem);
    edit((s) => {
      const list = (s[props.list] ??= []);
      let at = before() === "end" ? list.length : Number(before());
      if (!isNew) {
        list.splice(props.index, 1);
        if (at > props.index) at -= 1;
      }
      list.splice(Math.min(at, list.length), 0, route);
      props.onApply?.(s, isNew ? null : props.route, route);
    });
    props.onClose();
  };
  const remove = async () => {
    const yes = await ask({
      title: `Удалить «${props.title(props.route)}» из цепочки?`,
      text: "Маршрут уйдёт из цепочки после сохранения.",
      action: "Удалить",
    });
    if (!yes) return;
    edit((s) => {
      s[props.list].splice(props.index, 1);
      props.onRemove?.(s, props.route);
    });
    props.onClose();
  };

  return (
    <Modal title={isNew ? `Новый ${props.noun}` : props.title(props.route)} onClose={props.onClose}>
      <form class="mform" onSubmit={apply}>
        <div class="grid">
          {props.children(draft, set)}
          <Pick
            class="wide"
            label="Место в цепочке"
            options={[...items().map((_, i) => String(i)).filter((i) => Number(i) !== props.index), "end"]}
            labels={Object.fromEntries([
              ...items().map((r, i) => [String(i), `Перед ${i + 1}. ${props.title(r)}`]),
              ["end", "В конце цепочки"],
            ])}
            value={before()}
            onValue={setBefore}
          />
        </div>
        <Show when={props.extra}>
          <div class="bar">
            <span class="hint grow">Проверить, как звучит голос с этими настройками:</span>
            {props.extra(draft)}
          </div>
        </Show>
        <Show when={error()}>
          <p class="bad" role="alert">
            {error()}
          </p>
        </Show>
        <div class="bar end">
          <Show when={!isNew}>
            <button type="button" class="ghost danger" onClick={remove}>
              Удалить…
            </button>
          </Show>
          <span class="grow" />
          <button type="button" onClick={props.onClose}>
            Отмена
          </button>
          <button class="primary">Готово</button>
        </div>
      </form>
    </Modal>
  );
}

function LocalAsr() {
  return (
    <div class="card">
      <Check
        label="Сначала офлайн-распознавание колонки, облако — если фраза не распознана уверенно"
        value={!!cfg.local_asr}
        onValue={(v) =>
          edit((s) => {
            if (v) s.local_asr = {};
            else delete s.local_asr;
          })
        }
      />
      <Show when={cfg.local_asr}>
        <div class="grid">
          <Text
            class="wide"
            label="Лог maind"
            placeholder="/data/quasar/daemons_logs/maind.log"
            value={cfg.local_asr?.log}
            onValue={(v) => edit((s) => void put(s.local_asr, "log", v))}
          />
          <Num
            label="Мин. acoustic_score"
            placeholder="-0.5"
            value={cfg.local_asr?.min_score}
            onValue={(v) => edit((s) => void put(s.local_asr, "min_score", v))}
          />
          <Num
            label="Ждать фразу, мс"
            placeholder="150"
            value={cfg.local_asr?.wait_ms}
            onValue={(v) => edit((s) => void put(s.local_asr, "wait_ms", v))}
          />
        </div>
      </Show>
    </div>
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
      label="Доп. поля запроса (JSON)"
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
    <button type="button" disabled={playing()} onClick={() => preview(snapshot(props.route))}>
      {playing() ? "…" : "▶ Прослушать"}
    </button>
  );
}

function VoiceTest() {
  return (
    <div class="card">
      <div class="grid">
        <Text class="wide" label="Фраза для прослушивания" value={sample()} onValue={setSample} />
      </div>
      <p class="hint">
        Голос синтезируется ключами запущенного stationd: у нового провайдера сначала сохраните ключ. Кнопка
        «Прослушать» есть у каждого голоса и в его редакторе, там — с несохранёнными настройками.
      </p>
      <Show when={previewError()}>
        <p class="bad">{previewError()}</p>
      </Show>
    </div>
  );
}

function freeVoiceName() {
  const names = new Set(voiceNames());
  let n = names.size + 1;
  while (names.has(`voice${n}`)) n++;
  return `voice${n}`;
}

function checkVoice(r, index) {
  if (!r.name?.trim()) return "Укажите имя голоса.";
  if ((cfg.tts ?? []).some((o, i) => i !== index && o.name === r.name)) return `Голос «${r.name}» уже есть.`;
  if (kindAt(r) === "openai" && !r.voice?.trim()) return "Укажите голос модели.";
  if (!(r.pcm_rate > 0)) return "Частота PCM должна быть положительной.";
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
    <div class="card">
      <b>Какой голос звучит первым</b>
      <p class="hint">Остальные голоса остаются запасными в порядке цепочки.</p>
      <div class="grid">
        <Pick label="Выбор голоса" options={Object.keys(POLICY_MODES)} labels={POLICY_MODES} value={mode()} onValue={setMode} />
        <Switch>
          <Match when={mode() === "fixed"}>
            <Pick
              label="Голос"
              options={voiceNames()}
              value={cfg.voice_policy?.voice}
              onValue={(v) => edit((s) => void (s.voice_policy.voice = v))}
            />
          </Match>
          <Match when={mode() === "random" || mode() === "daily"}>
            <div class="f wide">
              <span>Голоса в ротации</span>
              <div class="chips">
                <For each={voiceNames()}>
                  {(n) => (
                    <Check label={n} value={cfg.voice_policy?.pool?.includes(n)} onValue={(on) => togglePool(n, on)} />
                  )}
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
    </div>
  );
}
