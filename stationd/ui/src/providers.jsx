import { createSignal, createStore, For, Show, snapshot } from "solid-js";
import { api } from "./api.js";
import { Actions } from "./create.jsx";
import { Modal, ask, say } from "./dialog.jsx";
import { Check, Pick, Text } from "./fields.jsx";
import { Limits } from "./limits.jsx";
import { CheckProvider, freshProvider, KIND_HINTS, KINDS, KindFields, providerProblem, withProvider } from "./speechkinds.jsx";
import { cfg, edit, keys, kindOf, newKeys, providerNames, put, setNewKeys, setPath } from "./state.js";

const STAGES = { stt: "распознавание", llm: "модели", tts: "голоса" };

const usedIn = (name) =>
  Object.keys(STAGES)
    .map((st) => [st, (cfg[st] ?? []).filter((r) => r.provider === name).length])
    .filter(([, n]) => n)
    .map(([st, n]) => `${STAGES[st]}: ${n}`);

/** A setter for `path` under `obj`; `keep` stores an empty string instead of removing it. */
const setter = (write) => (path, keep) => (v) =>
  write((obj) => {
    if (!keep) return void setPath(obj, path, v);
    const ks = path.split(".");
    const last = ks.pop();
    ks.reduce((o, k) => (o[k] ??= {}), obj)[last] = v;
  });

export function Providers(props) {
  const [adding, setAdding] = createSignal(false);
  const [balances, setBalances] = createSignal({});
  const [health, setHealth] = createSignal({});
  const check = () =>
    props.guard(async () => {
      const [status, speech] = await Promise.all([
        api("/api/status").then((r) => r.json()),
        api("/api/speech/health", { config: snapshot(cfg) }).then((r) => r.json()),
      ]);
      setBalances(Object.fromEntries(status.balances.map((b) => [b.provider, b])));
      setHealth(speech.providers);
    });

  return (
    <section>
      <div class="bar">
        <p class="hint grow">Ключи хранятся в файлах на колонке и сюда не возвращаются.</p>
        <button onClick={check}>Проверить связь и балансы</button>
      </div>
      <For each={providerNames()}>
        {(n) => {
          const used = () => usedIn(n);
          const p = () => cfg.providers[n];
          const balance = () => balances()[n];
          const state = () => health()[n];
          const set = setter((f) => edit((s) => f(s.providers[n])));
          return (
            <div class="card">
              <div class="bar">
                <b>{n}</b>
                <span class="badge">{KINDS[kindOf(p())] ?? kindOf(p())}</span>
                <Show when={kindOf(p()) === "openai"}>
                  <span class={["badge", keys[n] || newKeys[n] ? "ok" : "bad"]}>
                    {newKeys[n] ? "ключ будет заменён" : keys[n] ? "ключ задан" : "нет ключа"}
                  </span>
                </Show>
                <span class="hint grow">{used().length ? `в цепочках: ${used().join(", ")}` : "не используется"}</span>
                <button
                  class="small ghost danger"
                  disabled={used().length > 0}
                  title={used().length ? "Сначала уберите провайдера из цепочек" : ""}
                  onClick={async () => {
                    const yes = await ask({
                      title: `Удалить провайдера «${n}»?`,
                      text: "Файл ключа на колонке останется. Удаление вступит в силу после сохранения.",
                      action: "Удалить",
                    });
                    if (!yes) return;
                    setNewKeys((k) => void delete k[n]);
                    edit((s) => void delete s.providers[n]);
                  }}
                >
                  Удалить…
                </button>
              </div>
              <dl class="facts">
                <Show when={balance()}>
                  <div>
                    <dt>Баланс</dt>
                    <dd>
                      {balance().error ? (
                        <span class="bad" title={balance().error}>
                          не удалось узнать
                        </span>
                      ) : (
                        `$${balance().balance.toFixed(2)}`
                      )}
                    </dd>
                  </div>
                </Show>
                <Show when={balance()?.limits?.period_end}>
                  <div>
                    <dt>Подписка</dt>
                    <dd>до {new Date(balance().limits.period_end).toLocaleDateString("ru-RU")}</dd>
                  </div>
                </Show>
                <Show when={balance()?.limits}>
                  <div class="wide">
                    <Limits limits={balance().limits} />
                  </div>
                </Show>
                <Show when={state()}>
                  <div>
                    <dt>Связь</dt>
                    <dd class={state().ok ? "ok" : "bad"}>{state().ok ? state().detail : state().error}</dd>
                  </div>
                </Show>
              </dl>
              <div class="grid">
                <KindFields value={p()} set={set} error={providerProblem(p())} />
                <Show when={kindOf(p()) === "openai"}>
                  <Text label="Файл ключа" value={p()?.key_file} onValue={set("key_file")} />
                  <Text
                    type="password"
                    label="Новый ключ"
                    placeholder="не менять"
                    value={newKeys[n]}
                    onValue={(v) => setNewKeys((k) => void put(k, n, v.trim()))}
                  />
                  <Text
                    label="Путь решений маршрутизатора"
                    placeholder="известен для OpenRouter и CommandCode"
                    value={p()?.decisions_path}
                    onValue={set("decisions_path")}
                  />
                  <Check
                    label="Держать соединение открытым"
                    value={p()?.keep_warm !== false}
                    onValue={(on) => edit((s) => put(s.providers[n], "keep_warm", on ? undefined : false))}
                  />
                </Show>
                <CheckProvider name={n} config={() => snapshot(cfg)} />
              </div>
            </div>
          );
        }}
      </For>
      <button class="add" onClick={() => setAdding(true)}>
        + Добавить провайдера
      </button>
      <Show when={adding()}>
        <ProviderDialog onClose={() => setAdding(false)} />
      </Show>
    </section>
  );
}

function ProviderDialog(props) {
  const [name, setName] = createSignal("");
  const [key, setKey] = createSignal("");
  const [draft, setDraft] = createStore(freshProvider("openai", ""));
  const [tried, setTried] = createSignal(false);
  const kind = () => kindOf(draft);
  const set = setter(setDraft);
  const pickKind = (k) => setDraft((d) => {
    for (const field of Object.keys(d)) delete d[field];
    Object.assign(d, freshProvider(k, name().trim()));
  });
  const nameError = () => {
    const n = name().trim();
    if (!n) return "Нужно имя.";
    if (!/^[A-Za-z0-9_.-]+$/.test(n)) return "Имя — латиница, цифры, точка, дефис и _: из него получается имя файла ключа.";
    return cfg.providers?.[n] ? `Провайдер «${n}» уже есть.` : "";
  };
  const provider = () => {
    const p = structuredClone(snapshot(draft));
    if (kind() === "openai") p.key_file = `keys/${name().trim()}`;
    return p;
  };
  const add = (e) => {
    e.preventDefault();
    setTried(true);
    if (nameError() || providerProblem(draft)) return;
    const n = name().trim();
    edit((s) => {
      s.providers ??= {};
      s.providers[n] = provider();
    });
    if (kind() === "openai" && key().trim()) setNewKeys((k) => void put(k, n, key().trim()));
    say({ text: `Провайдер «${n}» добавлен. Его можно выбрать в маршрутах цепочек.` });
    props.onClose();
  };
  return (
    <Modal title="Новый провайдер" onClose={props.onClose}>
      <form class="mform" onSubmit={add}>
        <div class="grid">
          <Pick class="wide" label="Вид" options={Object.keys(KINDS)} labels={KINDS} value={kind()} onValue={pickKind} />
          <p class="hint wide">{KIND_HINTS[kind()]}</p>
          <Text label="Имя" placeholder={kind() === "openai" ? "openrouter" : kind()} value={name()} error={tried() && nameError()} onValue={setName} />
          <KindFields value={draft} set={set} error={tried() && providerProblem(draft)} />
          <Show when={kind() === "openai"}>
            <Text type="password" label="Ключ" placeholder="можно задать позже" value={key()} onValue={setKey} />
            <p class="hint wide">Ключ запишется в файл на колонке при сохранении и сюда не вернётся.</p>
          </Show>
          <Show when={kind() !== "openai" && !nameError() && !providerProblem(draft)}>
            <CheckProvider name={name().trim()} config={() => withProvider(name().trim(), provider())} />
          </Show>
        </div>
        <Actions onClose={props.onClose} />
      </form>
    </Modal>
  );
}
