import { createSignal, For, Show } from "solid-js";
import { api } from "./api.js";
import { Check, Text } from "./fields.jsx";
import { cfg, edit, keys, newKeys, providerNames, put, setNewKeys } from "./state.js";

const STAGES = { stt: "распознавание", llm: "модели", tts: "голоса" };

const usedIn = (name) =>
  Object.keys(STAGES)
    .map((st) => [st, (cfg[st] ?? []).filter((r) => r.provider === name).length])
    .filter(([, n]) => n)
    .map(([st, n]) => `${STAGES[st]}: ${n}`);

export function Providers(props) {
  const [name, setName] = createSignal("");
  const [balances, setBalances] = createSignal({});
  const add = () => {
    const n = name().trim();
    if (!n || cfg.providers?.[n]) return;
    edit((s) => {
      s.providers[n] = { base_url: "https://openrouter.ai/api/v1", key_file: `keys/${n}` };
    });
    setName("");
  };
  const checkBalances = () =>
    props.guard(async () => {
      const status = await (await api("/api/status")).json();
      setBalances(Object.fromEntries(status.balances.map((b) => [b.provider, b])));
    });

  return (
    <section>
      <div class="bar">
        <p class="hint grow">
          Ключи хранятся в файлах на колонке (права 600) и сюда никогда не возвращаются. Новый ключ запишется в
          файл при сохранении.
        </p>
        <button onClick={checkBalances}>Проверить балансы</button>
      </div>
      <For each={providerNames()}>
        {(n) => {
          const used = () => usedIn(n);
          const balance = () => balances()[n];
          return (
            <div class="card">
              <div class="bar">
                <b>{n}</b>
                <span class={["badge", keys[n] || newKeys[n] ? "ok" : "bad"]}>
                  {newKeys[n] ? "ключ будет заменён" : keys[n] ? "ключ задан" : "нет ключа"}
                </span>
                <span class="grow" />
                <button
                  class="ghost danger"
                  disabled={used().length > 0}
                  title={used().length ? "Сначала уберите провайдера из цепочек" : ""}
                  onClick={() => {
                    if (!confirm(`Удалить провайдера «${n}»?`)) return;
                    setNewKeys((k) => void delete k[n]);
                    edit((s) => void delete s.providers[n]);
                  }}
                >
                  Удалить…
                </button>
              </div>
              <dl class="facts">
                <div>
                  <dt>Используется</dt>
                  <dd>{used().join(", ") || "нигде"}</dd>
                </div>
                <Show when={balance()}>
                  <div>
                    <dt>Баланс</dt>
                    <dd>
                      {balance().error ? <span class="bad">{balance().error}</span> : `$${balance().balance.toFixed(2)}`}
                    </dd>
                  </div>
                </Show>
              </dl>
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
                  onValue={(v) => setNewKeys((k) => void put(k, n, v.trim()))}
                />
                <Check
                  label="Проверять баланс (OpenRouter /credits)"
                  value={cfg.providers[n]?.balance_check}
                  onValue={(v) => edit((s) => void (s.providers[n].balance_check = v))}
                />
              </div>
            </div>
          );
        }}
      </For>
      <div class="bar add">
        <input placeholder="имя провайдера" value={name()} onInput={(e) => setName(e.currentTarget.value)} />
        <button onClick={add}>Добавить провайдера</button>
      </div>
    </section>
  );
}
