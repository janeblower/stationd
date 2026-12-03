import { createSignal, For, Match, Show, Switch, onSettled, snapshot } from "solid-js";
import { AuthError, api, online } from "./api.js";
import { Chains } from "./chains.jsx";
import { Integrations } from "./integrations.jsx";
import { Log } from "./log.jsx";
import { Overview } from "./overview.jsx";
import { Providers } from "./providers.jsx";
import { Settings } from "./settings.jsx";
import { Skills } from "./skills.jsx";
import { Tools } from "./tools.jsx";
import { cfg, changedUnder, changes, loaded, newKeys } from "./state.js";

const PAGES = {
  overview: "Обзор",
  integrations: "Интеграции",
  skills: "Навыки",
  tools: "Инструменты",
  chains: "Цепочки",
  providers: "Провайдеры",
  settings: "Настройки",
  log: "Журнал",
};
// Config sections each page edits, for the per-page change count in the menu.
const OWNS = {
  integrations: [
    "skills.home_assistant.base_url",
    "skills.home_assistant.token_file",
    "skills.home_assistant.cache_s",
    "skills.weather",
    "skills.news",
    "skills.radio",
  ],
  skills: ["skills.disabled", "skills.home_assistant.domains"],
  chains: ["stt", "llm", "tts", "voice_policy", "local_asr"],
  providers: ["providers"],
  settings: ["assistant", "skills.timeout_ms", "timezone", "ui"],
};
const RESTART_POLL_MS = 1000;
const RESTART_WAIT_MS = 30000;

const pageFromHash = () => {
  const h = location.hash.slice(1);
  return Object.hasOwn(PAGES, h) ? h : "overview";
};

export function App() {
  const [phase, setPhase] = createSignal("loading");
  const [page, setPage] = createSignal(pageFromHash());
  const [message, setMessage] = createSignal(null);
  const [confirming, setConfirming] = createSignal(false);
  const [restarting, setRestarting] = createSignal(false);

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
    loaded(data.config, data.keys);
    setPhase("ready");
  };

  const save = () =>
    guard(async () => {
      setMessage(null);
      setRestarting(true);
      try {
        await api("/api/config", { config: snapshot(cfg), keys: snapshot(newKeys) });
        setConfirming(false);
        setMessage({ text: "Сохранено. stationd перезапускается, панель переподключится сама." });
        await waitForRestart();
        await load();
        setMessage({ text: "stationd снова на связи, сохранённые настройки действуют." });
      } finally {
        setRestarting(false);
      }
    });

  const discard = () => {
    if (confirm("Отменить все несохранённые правки?")) guard(load);
  };

  const logout = () =>
    guard(async () => {
      await api("/api/logout", {});
      setPhase("login");
    });

  const showPage = () => {
    setPage(pageFromHash());
    document.title = `${PAGES[page()]} · stationd`;
    window.scrollTo(0, 0);
  };

  onSettled(() => {
    window.addEventListener("hashchange", showPage);
    window.addEventListener("beforeunload", (e) => {
      if (changes().length) e.preventDefault();
    });
    showPage();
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
      <Match when={phase() === "ready"}>
        <div class="shell">
          <aside class="side">
            <a class="brand" href="#overview">
              stationd
            </a>
            <nav aria-label="Разделы">
              <For each={Object.keys(PAGES)}>
                {(p) => {
                  const count = () => (OWNS[p] ? changedUnder(OWNS[p]).length : 0);
                  return (
                    <a href={`#${p}`} class={{ on: page() === p }} aria-current={page() === p ? "page" : undefined}>
                      {PAGES[p]}
                      <Show when={count()}>
                        <span class="count" title="Несохранённые правки">
                          {count()}
                        </span>
                      </Show>
                    </a>
                  );
                }}
              </For>
            </nav>
            <button class="link logout" onClick={logout}>
              Выйти
            </button>
          </aside>
          <main>
            <header class="top">
              <h1>{PAGES[page()]}</h1>
              <span class={["conn", restarting() ? "wait" : online() ? "up" : "down"]}>
                {restarting() ? "Перезапуск…" : online() ? "На связи" : "Нет связи"}
              </span>
            </header>
            <fieldset class="page" disabled={restarting()}>
              <Switch>
                <Match when={page() === "overview"}>
                  <Overview guard={guard} />
                </Match>
                <Match when={page() === "integrations"}>
                  <Integrations />
                </Match>
                <Match when={page() === "skills"}>
                  <Skills />
                </Match>
                <Match when={page() === "tools"}>
                  <Tools guard={guard} />
                </Match>
                <Match when={page() === "chains"}>
                  <Chains />
                </Match>
                <Match when={page() === "providers"}>
                  <Providers guard={guard} />
                </Match>
                <Match when={page() === "settings"}>
                  <Settings />
                </Match>
                <Match when={page() === "log"}>
                  <Log />
                </Match>
              </Switch>
            </fieldset>
          </main>
        </div>
        <div class="dock">
          <Show when={message()}>
            <p class={["note", { bad: message()?.bad }]} role="status" onClick={() => setMessage(null)}>
              {message()?.text}
            </p>
          </Show>
          <Show when={changes().length && !restarting()}>
            <div class="savebar">
              <Show
                when={confirming()}
                fallback={
                  <>
                    <b class="grow">Несохранённых правок: {changes().length}</b>
                    <button class="ghost" onClick={discard}>
                      Отменить правки
                    </button>
                    <button class="primary" onClick={() => setConfirming(true)}>
                      Сохранить…
                    </button>
                  </>
                }
              >
                <div class="grow">
                  <b>Сохранить и перезапустить stationd?</b>
                  <p class="hint">
                    Текущий разговор прервётся. Панель дождётся нового процесса и подключится к нему сама.
                  </p>
                  <details>
                    <summary>Что изменится</summary>
                    <ul class="paths">
                      <For each={changes()}>{(p) => <li><code>{p}</code></li>}</For>
                    </ul>
                  </details>
                </div>
                <button onClick={() => setConfirming(false)}>Отмена</button>
                <button class="primary" onClick={save}>
                  Сохранить и перезапустить
                </button>
              </Show>
            </div>
          </Show>
        </div>
      </Match>
    </Switch>
  );

  async function waitForRestart() {
    const until = Date.now() + RESTART_WAIT_MS;
    await sleep(RESTART_POLL_MS);
    while (Date.now() < until) {
      try {
        await api("/api/log");
        return;
      } catch (e) {
        if (e instanceof AuthError) throw e;
        await sleep(RESTART_POLL_MS);
      }
    }
    throw new Error("stationd не поднялся за 30 с — проверьте лог на колонке");
  }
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

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
