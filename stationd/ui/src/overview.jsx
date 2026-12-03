import { createSignal, For, Show, onSettled } from "solid-js";
import { api } from "./api.js";
import { POLICY_MODES } from "./chains.jsx";
import { Limits } from "./limits.jsx";
import { CONNECTION_STATES, all, connectionState, health, skillState } from "./model.js";
import { cfg, changes } from "./state.js";

const route = (r) => (r ? `${r.provider} · ${r.model}` : "не задано");
const spares = (list) => (list?.length > 1 ? `и ещё запасных: ${list.length - 1}` : "без запасных");

export function Overview(props) {
  const [status, setStatus] = createSignal(null);
  const [checked, setChecked] = createSignal("");
  const refresh = () =>
    props.guard(async () => {
      setStatus(await (await api("/api/status")).json());
      setChecked(new Date().toLocaleTimeString("ru-RU"));
    });
  onSettled(() => {
    refresh();
  });

  const features = () => [
    ["Офлайн-распознавание", !!cfg.local_asr, "#chains"],
    ["Выбор голоса по правилу", !!cfg.voice_policy, "#chains"],
    ["Маршрутизатор", !!cfg.router?.enabled, "#router"],
  ];
  const connections = () => all(cfg, "connections").filter((c) => c.type !== "device");
  const skillsOk = () => all(cfg, "skills").filter((s) => skillState(cfg, s) === "ok").length;
  const seconds = (ms) => `${Math.ceil(ms / 1000)} с`;

  return (
    <section>
      <div class="card">
        <div class="bar">
          <b>stationd {status()?.version ?? ""}</b>
          <span class="grow" />
          <span class="hint">{checked() && `проверено в ${checked()}`}</span>
          <button onClick={refresh}>Обновить</button>
        </div>
        <dl class="facts">
          <For each={status()?.balances ?? []}>
            {(b) => (
              <div>
                <dt>Баланс {b.provider}</dt>
                <dd>
                  {b.error ? (
                    <span class="bad" title={b.error}>
                      не удалось узнать
                    </span>
                  ) : (
                    `$${b.balance.toFixed(2)}`
                  )}
                </dd>
              </div>
            )}
          </For>
          <For each={(status()?.balances ?? []).filter((b) => b.limits)}>
            {(b) => (
              <div class="wide">
                <dt>Лимиты ключа {b.provider}</dt>
                <Limits limits={b.limits} />
              </div>
            )}
          </For>
          <div>
            <dt>Панель</dt>
            <dd>
              <Show
                when={status()?.tls}
                fallback={<span class="warn">без шифрования (HTTP): пароль и сессия видны в сети</span>}
              >
                HTTPS, отпечаток сертификата SHA-256:
                <code class="fingerprint">{status().tls.fingerprint}</code>
                <span class="hint">Сверьте его с тем, что показывает браузер в предупреждении о сертификате.</span>
              </Show>
            </dd>
          </div>
          <Show when={status()?.cooldowns?.length}>
            <div>
              <dt>На паузе после ошибки</dt>
              <dd>
                <For each={status().cooldowns}>{(c) => <div>{c.route} — {seconds(c.remaining_ms)}</div>}</For>
              </dd>
            </div>
          </Show>
          <div>
            <dt>Настройки</dt>
            <dd>{changes().length ? `несохранённых правок: ${changes().length}` : "сохранённые действуют"}</dd>
          </div>
        </dl>
      </div>

      <h3>Цепочки</h3>
      <div class="columns">
        <a class="card tile" href="#chains">
          <span class="hint">Распознавание</span>
          <b>{cfg.local_asr ? "офлайн, затем " : ""}{route(cfg.stt?.[0])}</b>
          <span class="hint">{spares(cfg.stt)}</span>
        </a>
        <a class="card tile" href="#chains">
          <span class="hint">Модель</span>
          <b>{route(cfg.llm?.[0])}</b>
          <span class="hint">{spares(cfg.llm)}</span>
        </a>
        <a class="card tile" href="#chains">
          <span class="hint">Голос</span>
          <b>{cfg.voice_policy?.voice ?? cfg.tts?.[0]?.name ?? "не задан"}</b>
          <span class="hint">
            {POLICY_MODES[cfg.voice_policy?.mode ?? ""]}, {spares(cfg.tts)}
          </span>
        </a>
      </div>

      <h3>Возможности</h3>
      <div class="chips">
        <For each={features()}>
          {([name, on, href]) => (
            <a class={["chip", { off: !on }]} href={href}>
              {name}: {on ? "включено" : "выключено"}
            </a>
          )}
        </For>
        <a class="chip" href="#skills">
          Навыков работает: {skillsOk()} из {all(cfg, "skills").length}
        </a>
      </div>

      <h3>Подключения</h3>
      <div class="chips">
        <For each={connections()}>
          {(c) => {
            const state = () => connectionState(cfg, c.id);
            return (
              <a class={["chip", state()]} href="#connections" title={health()[c.id]?.error ?? ""}>
                {c.title}: {CONNECTION_STATES[state()]}
              </a>
            );
          }}
        </For>
      </div>
    </section>
  );
}
