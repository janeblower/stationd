import { createSignal, For, Match, Show, Switch, onSettled, snapshot } from "solid-js";
import { AuthError, api, online } from "./api.js";
import { Chains } from "./chains.jsx";
import { Connections } from "./connections.jsx";
import { ScriptImportHost } from "./create.jsx";
import { AskHost, ask, message, say } from "./dialog.jsx";
import { Log } from "./log.jsx";
import { Overview } from "./overview.jsx";
import { Providers } from "./providers.jsx";
import { Router } from "./router.jsx";
import { Settings } from "./settings.jsx";
import { Skills } from "./skills.jsx";
import { Tools } from "./tools.jsx";
import { loadCatalog, loadHealth } from "./model.js";
import { cfg, changedUnder, changes, loaded, newConnKeys, newKeys, revision } from "./state.js";

const PAGES = {
  overview: "Обзор",
  connections: "Подключения",
  tools: "Инструменты",
  skills: "Навыки",
  chains: "Цепочки",
  router: "Маршруты",
  providers: "Провайдеры",
  settings: "Настройки",
  log: "Журнал",
};
// The phone tab bar holds these; the rest open from «Ещё».
const PHONE_TABS = ["overview", "chains", "connections", "skills"];
const ICONS = {
  overview: () => (
    <>
      <rect x="3" y="3" width="7" height="7" rx="1.5" />
      <rect x="14" y="3" width="7" height="7" rx="1.5" />
      <rect x="3" y="14" width="7" height="7" rx="1.5" />
      <rect x="14" y="14" width="7" height="7" rx="1.5" />
    </>
  ),
  connections: () => <path d="M9 7V3M15 7V3M6 7h12v4a6 6 0 0 1-12 0zM12 17v4" />,
  tools: () => <path d="M14.5 6.5a4 4 0 0 0 5 5L12 19a2.1 2.1 0 0 1-3-3l7.5-7.5a4 4 0 0 0-5-5l2.5 2.5-1 2-2 1z" />,
  skills: () => <path d="M12 3l2.2 5.3L20 9l-4.4 3.8L17 19l-5-3-5 3 1.4-6.2L4 9l5.8-.7z" />,
  chains: () => (
    <>
      <circle cx="6" cy="6" r="2.5" />
      <circle cx="6" cy="18" r="2.5" />
      <circle cx="18" cy="12" r="2.5" />
      <path d="M8.5 6h3a3 3 0 0 1 3 3M8.5 18h3a3 3 0 0 0 3-3" />
    </>
  ),
  router: () => <path d="M4 12h6l4-6h6M14 18h6M10 12l4 6M17 3l3 3-3 3M17 15l3 3-3 3" />,
  providers: () => <path d="M7 18a4 4 0 0 1-.6-8A6 6 0 0 1 18 9a4.5 4.5 0 0 1-.5 9z" />,
  settings: () => (
    <>
      <circle cx="12" cy="12" r="3" />
      <path d="M12 2v3M12 19v3M4.9 4.9l2.1 2.1M17 17l2.1 2.1M2 12h3M19 12h3M4.9 19.1L7 17M17 7l2.1-2.1" />
    </>
  ),
  log: () => <path d="M5 6h14M5 12h14M5 18h9" />,
  more: () => (
    <>
      <circle cx="5" cy="12" r="1.3" />
      <circle cx="12" cy="12" r="1.3" />
      <circle cx="19" cy="12" r="1.3" />
    </>
  ),
};
const Icon = (props) => (
  <svg class="icon" viewBox="0 0 24 24" aria-hidden="true">
    {ICONS[props.name]()}
  </svg>
);
const Logo = () => (
  <svg class="logo" viewBox="0 0 22 22" aria-hidden="true">
    <circle cx="11" cy="11" r="9" />
    <circle cx="11" cy="11" r="3.2" />
  </svg>
);

const isConnection = (p) => /^plugins\.[^.]+\.connections(\.|$)/.test(p) || p.startsWith("connections.");
const isTool = (p) => /^plugins\.[^.]+\.tools(\.|$)/.test(p);
// Config sections each page edits, for the per-page change count in the menu.
const OWNS = {
  connections: isConnection,
  tools: isTool,
  skills: (p) => (p === "plugins" || p.startsWith("plugins.")) && !isConnection(p) && !isTool(p),
  chains: ["stt", "llm", "tts", "voice_policy", "local_asr"],
  router: ["router"],
  providers: ["providers"],
  settings: ["assistant", "tool_timeout_ms", "timezone", "ui"],
};
const owned = (o) => (typeof o === "function" ? changes().filter(o) : changedUnder(o));
const count = (p) => (OWNS[p] ? owned(OWNS[p]).length : 0);
const RESTART_POLL_MS = 1000;
const RESTART_WAIT_MS = 30000;

const THEMES = ["system", "light", "dark"];
const THEME_NAMES = { system: "как в системе", light: "светлая", dark: "тёмная" };
const THEME_KEY = "stationd-theme";
const [theme, setTheme] = createSignal(
  (() => {
    try {
      const t = localStorage.getItem(THEME_KEY);
      return THEMES.includes(t) ? t : "system";
    } catch {
      return "system";
    }
  })(),
);
document.documentElement.dataset.theme = theme();
function cycleTheme() {
  const next = THEMES[(THEMES.indexOf(theme()) + 1) % THEMES.length];
  setTheme(next);
  document.documentElement.dataset.theme = next;
  try {
    localStorage.setItem(THEME_KEY, next);
  } catch {}
}

const pageFromHash = () => {
  const h = location.hash.slice(1);
  return Object.hasOwn(PAGES, h) ? h : "overview";
};

export function App() {
  const [phase, setPhase] = createSignal("loading");
  const [page, setPage] = createSignal(pageFromHash());
  const [confirming, setConfirming] = createSignal(false);
  const [restarting, setRestarting] = createSignal(false);
  // Bumped on every load: pages remount, so no editor keeps text from the config before.
  const [generation, setGeneration] = createSignal(0);

  const guard = async (fn) => {
    try {
      await fn();
    } catch (e) {
      if (e instanceof AuthError) setPhase("login");
      else say({ bad: true, text: e.message });
    }
  };

  const load = async () => {
    const [data] = await Promise.all([(await api("/api/config")).json(), loadCatalog(), loadHealth()]);
    loaded(data.config, data.keys, data.connection_keys, data.revision);
    setGeneration((g) => g + 1);
    setPhase("ready");
  };

  const save = () =>
    guard(async () => {
      say(null);
      setRestarting(true);
      try {
        try {
          await api("/api/config", {
            config: snapshot(cfg),
            keys: snapshot(newKeys),
            connection_keys: snapshot(newConnKeys),
            revision: revision(),
          });
        } catch (e) {
          if (e.status !== 409) throw e;
          setConfirming(false);
          return stale();
        }
        setConfirming(false);
        say({ text: "Сохранено. stationd перезапускается, панель переподключится сама." });
        await waitForRestart();
        await load();
        say({ text: "stationd снова на связи, сохранённые настройки действуют." });
      } finally {
        setRestarting(false);
      }
    });

  // Another tab or a script saved since this copy was loaded; saving it would wipe that.
  const stale = async () => {
    const yes = await ask({
      title: "Конфиг изменился после загрузки панели",
      text:
        `Его сохранили в другой вкладке или на колонке. Ваши правки (${changes().length}) не сохранены: ` +
        "если сохранить их сейчас, чужие изменения пропадут. Загрузить свежий конфиг? Правки этой вкладки " +
        "будут сброшены — чтобы перенести их, нажмите «Отменить», запишите их и загрузите конфиг кнопкой «Отменить правки».",
      action: "Загрузить свежий",
      safe: true,
    });
    if (yes) await load();
  };

  const refreshHealth = () => guard(loadHealth);

  const discard = async () => {
    const yes = await ask({
      title: "Отменить все несохранённые правки?",
      text: `Правок: ${changes().length}. Панель вернётся к конфигу, с которым работает stationd.`,
      action: "Отменить правки",
    });
    if (yes) guard(load);
  };

  const logout = () =>
    guard(async () => {
      await api("/api/logout", {});
      setPhase("login");
    });

  const showPage = () => {
    // A set signal reads back its old value until the next flush, so the title uses the new page directly.
    const next = pageFromHash();
    setPage(next);
    document.title = `${PAGES[next]} · stationd`;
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

  const live = () => (restarting() ? ["wait", "Перезапуск…"] : online() ? ["on", "На связи"] : ["off", "Нет связи"]);

  return (
    <Switch>
      <Match when={phase() === "loading"}>
        <p class="center">Загрузка…</p>
      </Match>
      <Match when={phase() === "login"}>
        <Login onDone={() => guard(load)} />
      </Match>
      <Match when={phase() === "ready"}>
        <div class="app">
          <aside class="side">
            <a class="brand" href="#overview">
              <Logo />
              <b>stationd</b>
            </a>
            <nav class="tabs" aria-label="Разделы">
              <For each={Object.keys(PAGES)}>
                {(p) => (
                  <a href={`#${p}`} aria-current={page() === p ? "page" : undefined}>
                    <Icon name={p} />
                    <span>{PAGES[p]}</span>
                    <Show when={count(p)}>
                      <span class="n" title="Несохранённые правки">
                        {count(p)}
                      </span>
                    </Show>
                  </a>
                )}
              </For>
            </nav>
            <div class="foot">
              <span class={["live", live()[0]]} role="status">
                <span class="dot" />
                {live()[1]}
              </span>
              <Prefs onLogout={logout} />
            </div>
          </aside>
          <main>
            <header class="top">
              <h1>{PAGES[page()]}</h1>
              <span class="grow" />
              <span class={["live", "narrow", live()[0]]}>
                <span class="dot" />
                {live()[1]}
              </span>
            </header>
            <fieldset class={["body", { wide: page() === "chains" }]} disabled={restarting()}>
              <Show when={generation()} keyed>
                {() => (
                  <Switch>
                    <Match when={page() === "overview"}>
                      <Overview guard={guard} />
                    </Match>
                    <Match when={page() === "connections"}>
                      <Connections refresh={refreshHealth} guard={guard} />
                    </Match>
                    <Match when={page() === "tools"}>
                      <Tools guard={guard} refresh={loadHealth} />
                    </Match>
                    <Match when={page() === "skills"}>
                      <Skills guard={guard} refresh={refreshHealth} />
                    </Match>
                    <Match when={page() === "chains"}>
                      <Chains guard={guard} />
                    </Match>
                    <Match when={page() === "router"}>
                      <Router />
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
                )}
              </Show>
              <Show when={changes().length && !restarting()}>
                <div class="savebar" role="region" aria-label="Несохранённые правки">
                  <Show
                    when={confirming()}
                    fallback={
                      <>
                        <span class="dot warn" />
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
                    <button onClick={() => setConfirming(false)}>Отменить</button>
                    <button class="primary" onClick={save}>
                      Сохранить и перезапустить
                    </button>
                  </Show>
                </div>
              </Show>
            </fieldset>
          </main>
        </div>
        <MobileBar page={page()} onLogout={logout} />
        <AskHost />
        <ScriptImportHost guard={guard} />
        <Show when={message()}>
          <div class={["toast", { bad: message()?.bad }]} role={message()?.bad ? "alert" : "status"}>
            <span class="grow">{message()?.text}</span>
            <button class="x" aria-label="Закрыть" onClick={() => say(null)}>
              ×
            </button>
          </div>
        </Show>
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

function Prefs(props) {
  const label = () => `Тема: ${THEME_NAMES[theme()]}. Переключить тему`;
  return (
    <div class="prefs">
      <button class="icon-btn" title={label()} aria-label={label()} onClick={cycleTheme}>
        {theme() === "light" ? "☀" : theme() === "dark" ? "☾" : "◐"}
      </button>
      <button class="ghost" onClick={props.onLogout}>
        Выйти
      </button>
    </div>
  );
}

function MobileBar(props) {
  const [open, setOpen] = createSignal(false);
  const rest = Object.keys(PAGES).filter((p) => !PHONE_TABS.includes(p));
  return (
    <div class="mobile">
      <Show when={open()}>
        <div class="backdrop" onClick={() => setOpen(false)} />
        <div class="sheet">
          <For each={rest}>
            {(p) => (
              <a href={`#${p}`} aria-current={props.page === p ? "page" : undefined} onClick={() => setOpen(false)}>
                <Icon name={p} />
                {PAGES[p]}
                <Show when={count(p)}>
                  <span class="n">{count(p)}</span>
                </Show>
              </a>
            )}
          </For>
          <Prefs onLogout={props.onLogout} />
        </div>
      </Show>
      <nav class="tabbar" aria-label="Разделы">
        <For each={PHONE_TABS}>
          {(p) => (
            <a href={`#${p}`} aria-current={props.page === p ? "page" : undefined} onClick={() => setOpen(false)}>
              <Icon name={p} />
              <span>{PAGES[p]}</span>
              <Show when={count(p)}>
                <span class="n">{count(p)}</span>
              </Show>
            </a>
          )}
        </For>
        <button class={{ on: rest.includes(props.page) }} aria-expanded={String(open())} onClick={() => setOpen(!open())}>
          <Icon name="more" />
          <span>Ещё</span>
        </button>
      </nav>
    </div>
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
    <div class="login">
      <form class="card" onSubmit={submit}>
        <Logo />
        <h1>Вход в stationd</h1>
        <p class="hint">Пароль панели задан в файле на колонке.</p>
        <input
          type="password"
          placeholder="Пароль"
          aria-label="Пароль"
          autocomplete="current-password"
          value={password()}
          onInput={(e) => setPassword(e.currentTarget.value)}
        />
        <button class="primary" disabled={busy()}>
          Войти
        </button>
        <Show when={error()}>
          <p class="bad" role="alert">
            {error()}
          </p>
        </Show>
      </form>
    </div>
  );
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
