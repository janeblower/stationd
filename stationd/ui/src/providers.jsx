import { createSignal, For, Show } from "solid-js";
import { api } from "./api.js";
import { Actions } from "./create.jsx";
import { Modal, ask, say } from "./dialog.jsx";
import { Check, Text } from "./fields.jsx";
import { cfg, edit, keys, newKeys, providerNames, put, setNewKeys } from "./state.js";

const STAGES = { stt: "распознавание", llm: "модели", tts: "голоса" };

const usedIn = (name) =>
  Object.keys(STAGES)
    .map((st) => [st, (cfg[st] ?? []).filter((r) => r.provider === name).length])
    .filter(([, n]) => n)
    .map(([st, n]) => `${STAGES[st]}: ${n}`);

export function Providers(props) {
  const [adding, setAdding] = createSignal(false);
  const [balances, setBalances] = createSignal({});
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
  const [url, setUrl] = createSignal("https://openrouter.ai/api/v1");
  const [key, setKey] = createSignal("");
  const [balance, setBalance] = createSignal(false);
  const [tried, setTried] = createSignal(false);
  const nameError = () => {
    const n = name().trim();
    if (!n) return "Нужно имя.";
    if (!/^[A-Za-z0-9_.-]+$/.test(n)) return "Имя — латиница, цифры, точка, дефис и _: из него получается имя файла ключа.";
    return cfg.providers?.[n] ? `Провайдер «${n}» уже есть.` : "";
  };
  const urlError = () => (/^https?:\/\/[^/\s]+/.test(url().trim()) ? "" : "Нужен адрес вида https://сервер/v1");
  const add = (e) => {
    e.preventDefault();
    setTried(true);
    if (nameError() || urlError()) return;
    const n = name().trim();
    edit((s) => {
      s.providers ??= {};
      s.providers[n] = { base_url: url().trim(), key_file: `keys/${n}`, ...(balance() ? { balance_check: true } : {}) };
    });
    if (key().trim()) setNewKeys((k) => void put(k, n, key().trim()));
    say({ text: `Провайдер «${n}» добавлен. Его можно выбрать в маршрутах цепочек.` });
    props.onClose();
  };
  return (
    <Modal title="Новый провайдер" onClose={props.onClose}>
      <form class="mform" onSubmit={add}>
        <p class="hint">Сервис с API, совместимым с OpenAI: распознавание, модели и голоса берутся у провайдеров.</p>
        <div class="grid">
          <Text label="Имя" placeholder="openrouter" value={name()} error={tried() && nameError()} onValue={setName} />
          <Text class="wide" label="Адрес API" value={url()} error={tried() && urlError()} onValue={setUrl} />
          <Text type="password" label="Ключ" placeholder="можно задать позже" value={key()} onValue={setKey} />
          <Check label="Проверять баланс (OpenRouter /credits)" value={balance()} onValue={setBalance} />
        </div>
        <p class="hint">Ключ запишется в файл на колонке при сохранении и сюда не вернётся.</p>
        <Actions onClose={props.onClose} />
      </form>
    </Modal>
  );
}
