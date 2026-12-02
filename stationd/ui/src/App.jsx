import { createSignal, For, Match, Show, Switch, onSettled, snapshot } from "solid-js";
import { AuthError, api } from "./api.js";
import { Assistant, Models, Providers, Speech, Voices } from "./pages.jsx";
import { cfg, dirty, newKeys, setCfg, setDirty, setKeys, setNewKeys } from "./state.js";

const TABS = {
  status: "Статус",
  providers: "Провайдеры",
  stt: "Распознавание",
  llm: "Модели",
  tts: "Голоса",
  assistant: "Ассистент",
};
const RESTART_POLL_MS = 1000;
const RESTART_WAIT_MS = 30000;

export function App() {
  const [phase, setPhase] = createSignal("loading");
  const [tab, setTab] = createSignal("status");
  const [message, setMessage] = createSignal(null);

  const guard = async (fn) => {
    try {
      await fn();
    } catch (e) {
      if (e instanceof AuthError) setPhase("login");
      else setMessage({ bad: true, text: e.message });
    }
  };

  const load = async () => {
    const data = await (await api("/api/config")).json();
    setCfg(() => data.config);
    setKeys(() => data.keys);
    setNewKeys(() => ({}));
    setDirty(false);
    setPhase("ready");
  };

  const save = () =>
    guard(async () => {
      setMessage(null);
      const keys = snapshot(newKeys);
      await api("/api/config", { config: snapshot(cfg), keys });
      setPhase("restarting");
      await waitForRestart();
      await load();
      setMessage({ text: "Сохранено, stationd перезапущен." });
    });

  const waitForRestart = async () => {
    const until = Date.now() + RESTART_WAIT_MS;
    await sleep(RESTART_POLL_MS);
    while (Date.now() < until) {
      try {
        await api("/api/config");
        return;
      } catch (e) {
        if (e instanceof AuthError) throw e;
        await sleep(RESTART_POLL_MS);
      }
    }
    throw new Error("stationd не поднялся за 30 с — проверьте лог на колонке");
  };

  const logout = () =>
    guard(async () => {
      await api("/api/logout", {});
      setPhase("login");
    });

  onSettled(() => {
    guard(load);
  });

  return (
    <Switch>
      <Match when={phase() === "loading"}>
        <p class="center">Загрузка…</p>
      </Match>
      <Match when={phase() === "login"}>
        <Login onDone={() => guard(load)} />
      </Match>
      <Match when={phase() === "restarting"}>
        <p class="center">Сохранено. Перезапуск stationd…</p>
      </Match>
      <Match when={phase() === "ready"}>
        <header>
          <h1>stationd</h1>
          <nav>
            <For each={Object.keys(TABS)}>
              {(t) => (
                <button class={{ on: tab() === t }} onClick={() => setTab(t)}>
                  {TABS[t]}
                </button>
              )}
            </For>
          </nav>
          <button class="link" onClick={logout}>
            Выйти
          </button>
        </header>
        <main>
          <Show when={message()}>
            <p class={["note", { bad: message()?.bad }]} onClick={() => setMessage(null)}>
              {message()?.text}
            </p>
          </Show>
          <Switch>
            <Match when={tab() === "status"}>
              <Status guard={guard} />
            </Match>
            <Match when={tab() === "providers"}>
              <Providers />
            </Match>
            <Match when={tab() === "stt"}>
              <Speech />
            </Match>
            <Match when={tab() === "llm"}>
              <Models />
            </Match>
            <Match when={tab() === "tts"}>
              <Voices />
            </Match>
            <Match when={tab() === "assistant"}>
              <Assistant />
            </Match>
          </Switch>
        </main>
        <Show when={dirty()}>
          <footer>
            <span>Есть несохранённые изменения</span>
            <button class="ghost" onClick={() => guard(load)}>
              Отменить
            </button>
            <button class="primary" onClick={save}>
              Сохранить и перезапустить
            </button>
          </footer>
        </Show>
      </Match>
    </Switch>
  );
}

function Login(props) {
  const [password, setPassword] = createSignal("");
  const [error, setError] = createSignal("");
  const [busy, setBusy] = createSignal(false);
  const submit = async (e) => {
    e.preventDefault();
    setBusy(true);
    setError("");
    try {
      await api("/api/login", { password: password() });
      setPassword("");
      props.onDone();
    } catch (err) {
      setError(err.message === "wrong password" ? "Неверный пароль" : err.message);
    } finally {
      setBusy(false);
    }
  };
  return (
    <form class="login card" onSubmit={submit}>
      <h1>stationd</h1>
      <input
        type="password"
        placeholder="Пароль"
        autocomplete="current-password"
        value={password()}
        onInput={(e) => setPassword(e.currentTarget.value)}
      />
      <button class="primary" disabled={busy()}>
        Войти
      </button>
      <Show when={error()}>
        <p class="bad">{error()}</p>
      </Show>
    </form>
  );
}

function Status(props) {
  const [status, setStatus] = createSignal(null);
  const refresh = () => props.guard(async () => setStatus(await (await api("/api/status")).json()));
  onSettled(() => {
    refresh();
  });
  return (
    <section>
      <div class="card">
        <div class="bar">
          <b>stationd {status()?.version ?? ""}</b>
          <span class="grow" />
          <button onClick={refresh}>Обновить</button>
        </div>
        <For each={status()?.balances ?? []}>
          {(b) => (
            <p>
              Баланс {b.provider}:{" "}
              {b.error ? <span class="bad">{b.error}</span> : <b>${b.balance.toFixed(2)}</b>}
            </p>
          )}
        </For>
      </div>
      <h3>Журнал</h3>
      <pre class="log">{(status()?.log ?? []).slice().reverse().join("\n")}</pre>
    </section>
  );
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
