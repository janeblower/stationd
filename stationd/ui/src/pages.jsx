import { createSignal, For, Show, Switch, Match, Repeat } from "solid-js";
import { api } from "./api.js";
import { Area, Check, Num, Pick, RouteBar, Text, moveItem, put } from "./fields.jsx";
import { cfg, edit, keys, newKeys, providerNames, setDirty, setNewKeys, voiceNames } from "./state.js";

export function Providers() {
  const [name, setName] = createSignal("");
  const add = () => {
    const n = name().trim();
    if (!n || cfg.providers?.[n]) return;
    edit((s) => {
      s.providers[n] = { base_url: "https://openrouter.ai/api/v1", key_file: `keys/${n}` };
    });
    setName("");
  };
  return (
    <section>
      <p class="hint">
        Ключи хранятся в файлах на колонке (права 600) и сюда никогда не возвращаются. Новый ключ
        запишется в файл при сохранении.
      </p>
      <For each={providerNames()}>
        {(n) => (
          <div class="card">
            <div class="bar">
              <b>{n}</b>
              <span class={["badge", keys[n] || newKeys[n] ? "ok" : "bad"]}>
                {newKeys[n] ? "ключ будет заменён" : keys[n] ? "ключ задан" : "нет ключа"}
              </span>
              <span class="grow" />
              <button
                class="icon danger"
                title="Удалить"
                onClick={() =>
                  edit((s) => {
                    delete s.providers[n];
                  })
                }
              >
                ✕
              </button>
            </div>
            <div class="grid">
              <Text
                class="wide"
                label="Адрес API"
                value={cfg.providers[n]?.base_url}
                onValue={(v) => edit((s) => void (s.providers[n].base_url = v))}
              />
              <Text
                label="Файл ключа"
                value={cfg.providers[n]?.key_file}
                onValue={(v) => edit((s) => void (s.providers[n].key_file = v))}
              />
              <Text
                type="password"
                label="Новый ключ"
                placeholder="не менять"
                value={newKeys[n]}
                onValue={(v) => {
                  setNewKeys((k) => void put(k, n, v.trim()));
                  setDirty(true);
                }}
              />
              <Check
                label="Проверять баланс (OpenRouter /credits)"
                value={cfg.providers[n]?.balance_check}
                onValue={(v) => edit((s) => void put(s.providers[n], "balance_check", v || undefined))}
              />
            </div>
          </div>
        )}
      </For>
      <div class="bar add">
        <input placeholder="имя провайдера" value={name()} onInput={(e) => setName(e.currentTarget.value)} />
        <button onClick={add}>Добавить провайдера</button>
      </div>
    </section>
  );
}

export function Speech() {
  const enabled = () => !!cfg.local_asr;
  return (
    <section>
      <div class="card">
        <div class="bar">
          <Check
            label="Сначала офлайн-распознавание колонки"
            value={enabled()}
            onValue={(v) =>
              edit((s) => {
                if (v) s.local_asr = {};
                else delete s.local_asr;
              })
            }
          />
        </div>
        <Show when={enabled()}>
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
      <h3>Облачное распознавание — по порядку</h3>
      <Chain
        list="stt"
        fresh={() => ({ provider: providerNames()[0] ?? "", model: "", language: "ru" })}
        title={(r) => `${r.provider} · ${r.model}`}
      >
        {(r, set) => (
          <>
            <Pick label="Провайдер" options={providerNames()} value={r.provider} onValue={set("provider")} />
            <Text label="Модель" value={r.model} onValue={set("model")} />
            <Text label="Язык" placeholder="авто" value={r.language} onValue={set("language")} />
            <Num label="Таймаут, мс" placeholder="4000" value={r.timeout_ms} onValue={set("timeout_ms")} />
          </>
        )}
      </Chain>
    </section>
  );
}

export function Models() {
  return (
    <section>
      <p class="hint">Следующая модель пробуется, если предыдущая не ответила или ответила ошибкой.</p>
      <Chain
        list="llm"
        fresh={() => ({ provider: providerNames()[0] ?? "", model: "" })}
        title={(r) => `${r.provider} · ${r.model}`}
      >
        {(r, set) => (
          <>
            <Pick label="Провайдер" options={providerNames()} value={r.provider} onValue={set("provider")} />
            <Text label="Модель" value={r.model} onValue={set("model")} />
            <Num label="Таймаут, мс" placeholder="6000" value={r.timeout_ms} onValue={set("timeout_ms")} />
            <Num label="max_tokens" value={r.max_tokens} onValue={set("max_tokens")} />
            <Num label="temperature" value={r.temperature} onValue={set("temperature")} />
            <Extra value={r.extra} onValue={set("extra")} />
          </>
        )}
      </Chain>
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
      label="Доп. поля запроса (JSON)"
      placeholder='{"reasoning": {"enabled": false}}'
      value={text()}
      error={error()}
      onValue={setText}
      onCommit={commit}
    />
  );
}

const SAMPLE = "Привет! Я ваша колонка. Чем могу помочь?";
const DAYS = ["Пн", "Вт", "Ср", "Чт", "Пт", "Сб", "Вс"];
const MODES = { "": "по порядку списка", fixed: "один голос", random: "случайный на разговор", daily: "новый каждый день", weekdays: "по дням недели" };

export function Voices() {
  const [sample, setSample] = createSignal(SAMPLE);
  const [playing, setPlaying] = createSignal("");
  const [error, setError] = createSignal("");
  const preview = async (route) => {
    setPlaying(route.name);
    setError("");
    try {
      const resp = await api("/api/preview", { route, text: sample() });
      const url = URL.createObjectURL(await resp.blob());
      const audio = new Audio(url);
      audio.onended = () => URL.revokeObjectURL(url);
      await audio.play();
    } catch (e) {
      setError(`${route.name}: ${e.message}`);
    } finally {
      setPlaying("");
    }
  };
  return (
    <section>
      <Policy />
      <div class="card">
        <Text class="wide" label="Фраза для прослушивания" value={sample()} onValue={setSample} />
        <p class="hint">Прослушивание идёт через ключи запущенного stationd: нового провайдера сначала сохраните.</p>
        <Show when={error()}>
          <p class="bad">{error()}</p>
        </Show>
      </div>
      <h3>Голоса — запасные по порядку</h3>
      <Chain
        list="tts"
        fresh={() => ({ name: `voice${(cfg.tts?.length ?? 0) + 1}`, provider: providerNames()[0] ?? "", model: "", voice: "", pcm_rate: 24000 })}
        title={(r) => r.name}
        extra={(r) => (
          <button disabled={!!playing()} onClick={() => preview({ ...r })}>
            {playing() === r.name ? "…" : "▶ Прослушать"}
          </button>
        )}
      >
        {(r, set) => (
          <>
            <Text label="Имя" value={r.name} onValue={set("name")} />
            <Pick label="Провайдер" options={providerNames()} value={r.provider} onValue={set("provider")} />
            <Text label="Модель" value={r.model} onValue={set("model")} />
            <Text label="Голос" value={r.voice} onValue={set("voice")} />
            <Num label="Частота PCM, Гц" value={r.pcm_rate} onValue={set("pcm_rate")} />
            <Num label="Таймаут, мс" placeholder="4000" value={r.timeout_ms} onValue={set("timeout_ms")} />
            <Num label="Скорость" placeholder="1.0" value={r.speed} onValue={set("speed")} />
            <Area label="Указания по манере речи" value={r.instructions} onValue={set("instructions")} />
          </>
        )}
      </Chain>
    </section>
  );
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
      <div class="grid">
        <Pick label="Выбор голоса" options={Object.keys(MODES)} labels={MODES} value={mode()} onValue={setMode} />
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
      <p class="hint">Остальные голоса остаются запасными в порядке списка.</p>
    </div>
  );
}

export function Assistant() {
  const set = (k) => (v) => edit((s) => void put(s.assistant, k, v));
  const setUi = (k) => (v) => edit((s) => void (s.ui[k] = v));
  return (
    <section>
      <div class="card grid">
        <Area label="Системный промпт" rows={8} value={cfg.assistant?.system_prompt} onValue={(v) => edit((s) => void (s.assistant.system_prompt = v))} />
        <Text class="wide" label="Фраза при ошибке" value={cfg.assistant?.error_phrase} onValue={(v) => edit((s) => void (s.assistant.error_phrase = v))} />
        <Text class="wide" label="Фраза, когда кончились деньги" value={cfg.assistant?.no_balance_phrase} onValue={(v) => edit((s) => void (s.assistant.no_balance_phrase = v))} />
        <Num label="Помнить реплик" placeholder="6" value={cfg.assistant?.history_turns} onValue={set("history_turns")} />
        <Num label="Забывать через, с" placeholder="300" value={cfg.assistant?.history_ttl_s} onValue={set("history_ttl_s")} />
        <Text label="Папка готовых фраз" placeholder="phrases" value={cfg.assistant?.phrases_dir} onValue={set("phrases_dir")} />
      </div>
      <h3>Система</h3>
      <div class="card grid">
        <Text label="Часовой пояс" placeholder="Europe/Moscow" value={cfg.timezone} onValue={(v) => edit((s) => void (s.timezone = v))} />
        <Text label="Адрес для aliced" value={cfg.listen} onValue={(v) => edit((s) => void (s.listen = v))} />
        <Show when={cfg.ui}>
          <Text label="Адрес веб-интерфейса" value={cfg.ui?.listen} onValue={setUi("listen")} />
          <Text label="Файл пароля" value={cfg.ui?.password_file} onValue={setUi("password_file")} />
        </Show>
      </div>
    </section>
  );
}

/** An ordered fallback chain `cfg[list]`, edited in place. */
function Chain(props) {
  const items = () => cfg[props.list] ?? [];
  const add = () => edit((s) => void (s[props.list] ??= []).push(props.fresh()));
  return (
    <>
      <For each={items()}>
        {(r, i) => {
          const set = (k) => (v) => edit((s) => void put(s[props.list][i()], k, v));
          return (
            <div class="card">
              <RouteBar
                title={`${i() + 1}. ${props.title(r)}`}
                index={i()}
                count={items().length}
                onMove={(d) => edit((s) => moveItem(s[props.list], i(), d))}
                onRemove={() => edit((s) => void s[props.list].splice(i(), 1))}
              >
                {props.extra?.(r)}
              </RouteBar>
              <div class="grid">{props.children(r, set)}</div>
            </div>
          );
        }}
      </For>
      <button class="add" onClick={add}>
        + Добавить
      </button>
    </>
  );
}
