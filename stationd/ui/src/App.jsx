import { createSignal, For, Match, Show, Switch, onSettled, snapshot } from "solid-js";
import { AuthError, api, online } from "./api.js";
import { Connections } from "./connections.jsx";
import { ScriptImportHost } from "./create.jsx";
import { AskHost, ask, message, say } from "./dialog.jsx";
import { all, connectionState, loadCatalog, loadHealth } from "./model.js";
import { GROUPS, PAGES, isAlias, parseHash, route, setRoute } from "./nav.js";
import { Overview } from "./overview.jsx";
import { Path } from "./path.jsx";
import { Providers } from "./providers.jsx";
import { Settings } from "./settings.jsx";
import { Skills } from "./skills.jsx";
import { Talks } from "./talks.jsx";
import { Wifi } from "./wifi.jsx";
import { cfg, changedUnder, changes, loaded, newConnKeys, newKeys, revision } from "./state.js";
import { THEME_NAMES, cycleTheme, theme } from "./theme.js";

// The phone tab bar holds these; the rest open from «Ещё».
const PHONE_TABS = ["overview", "talks", "path", "skills"];
const ICONS = {
  overview: () => <path d="M3 12h4l3-8 4 16 3-8h4" />,
  talks: () => <path d="M5 6h14M5 12h14M5 18h9" />,
  path: () => (
    <>
      <circle cx="5" cy="12" r="2" />
      <circle cx="12" cy="12" r="2" />
      <circle cx="19" cy="12" r="2" />
      <path d="M7 12h3M14 12h3" />
    </>
  ),
  skills: () => <path d="M12 3l2.2 5.3L20 9l-4.4 3.8L17 19l-5-3-5 3 1.4-6.2L4 9l5.8-.7z" />,
  connections: () => <path d="M9 7V3M15 7V3M6 7h12v4a6 6 0 0 1-12 0zM12 17v4" />,
  providers: () => <path d="M7 18a4 4 0 0 1-.6-8A6 6 0 0 1 18 9a4.5 4.5 0 0 1-.5 9z" />,
  settings: () => (
    <>
      <circle cx="12" cy="12" r="3" />
      <path d="M12 2v3M12 19v3M4.9 4.9l2.1 2.1M17 17l2.1 2.1M2 12h3M19 12h3M4.9 19.1L7 17M17 7l2.1-2.1" />
    </>
  ),
  wifi: () => <path d="M2 9a15 15 0 0 1 20 0M5.5 12.5a10 10 0 0 1 13 0M9 16a5 5 0 0 1 6 0M12 19.5h.01" />,
  more: () => (
    <>
      <circle cx="5" cy="12" r="1.3" />
      <circle cx="12" cy="12" r="1.3" />
      <circle cx="19" cy="12" r="1.3" />
    </>
  ),
  system: () => (
    <>
      <circle cx="12" cy="12" r="8" />
      <path d="M12 4v16a8 8 0 0 0 0-16z" fill="currentColor" />
    </>
  ),
  light: () => (
    <>
      <circle cx="12" cy="12" r="4" />
      <path d="M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4" />
    </>
  ),
  dark: () => <path d="M20 14.5A8 8 0 0 1 9.5 4a8 8 0 1 0 10.5 10.5z" />,
};
export const Icon = (props) => (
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
// Config sections each page edits, for the per-page change count in the menu.
const OWNS = {
  path: ["stt", "llm", "tts", "voice_policy", "local_asr", "capture", "router", "fillers", "user_voice"],
  skills: (p) => (p === "plugins" || p.startsWith("plugins.")) && !isConnection(p),
  connections: isConnection,
  providers: ["providers"],
  settings: ["assistant", "tool_timeout_ms", "timezone", "ui"],
};
const owned = (o) => (typeof o === "function" ? changes().filter(o) : changedUnder(o));
const count = (p) => (OWNS[p] ? owned(OWNS[p]).length : 0);
const anyDown = () => all(cfg, "connections").some((c) => connectionState(cfg, c.id) === "down");
const RESTART_POLL_MS = 1000;
const RESTART_WAIT_MS = 30000;

function Mark(props) {
  return (
    <Show when={count(props.page)} fallback={props.page === "connections" && anyDown() ? <span class="dot bad" title="Есть недоступные" /> : null}>
      <span class="n" title="Несохранённые правки">
        {count(props.page)}
      </span>
    </Show>
  );
}

export function App() {
  const [phase, setPhase] = createSignal("loading");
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
    if (isAlias(location.hash)) {
      location.replace(`#${parseHash(location.hash).page}${parseHash(location.hash).rest.map((p) => `/${p}`).join("")}`);
      return;
    }
    // A set signal reads back its old value until the next flush, so the title uses the new route directly.
    const next = parseHash(location.hash);
    const pageChanged = next.page !== route().page;
    setRoute(next);
    document.title = `${PAGES[next.page]} · stationd`;
    if (pageChanged) window.scrollTo(0, 0);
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
  const page = () => route().page;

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
              stationd
            </a>
            <nav class="tabs" aria-label="Разделы">
              <For each={GROUPS}>
                {([group, pages]) => (
                  <>
                    <span class="navgroup">{group}</span>
                    <For each={pages}>
                      {(p) => (
                        <a href={`#${p}`} aria-current={page() === p ? "page" : undefined}>
                          <Icon name={p} />
                          <span>{PAGES[p]}</span>
                          <Mark page={p} />
                        </a>
                      )}
                    </For>
                  </>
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
              <b class="grow" style={{ "font-size": "20px" }}>{PAGES[page()]}</b>
              <span class={["live", live()[0]]}>
                <span class="dot" />
                {live()[1]}
              </span>
            </header>
            <fieldset class="body" disabled={restarting()}>
              <Show when={generation()} keyed>
                {() => (
                  <Switch>
                    <Match when={page() === "overview"}>
                      <Overview guard={guard} />
                    </Match>
                    <Match when={page() === "talks"}>
                      <Talks guard={guard} />
                    </Match>
                    <Match when={page() === "path"}>
                      <Path guard={guard} />
                    </Match>
                    <Match when={page() === "skills"}>
                      <Skills guard={guard} refresh={refreshHealth} />
                    </Match>
                    <Match when={page() === "connections"}>
                      <Connections refresh={refreshHealth} guard={guard} />
                    </Match>
                    <Match when={page() === "providers"}>
                      <Providers guard={guard} />
                    </Match>
                    <Match when={page() === "wifi"}>
                      <Wifi guard={guard} />
                    </Match>
                    <Match when={page() === "settings"}>
                      <Settings />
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
                        <b class="grow">Правок: {changes().length}</b>
                        <button class="ghost" onClick={discard}>
                          Отменить
                        </button>
                        <button class="primary" onClick={() => setConfirming(true)}>
                          Сохранить…
                        </button>
                      </>
                    }
                  >
                    <div class="grow">
                      <b>Сохранить и перезапустить stationd?</b>
                      <p class="hint">Текущий разговор прервётся, панель переподключится сама.</p>
                      <details>
                        <summary>Что изменится</summary>
                        <ul class="paths">
                          <For each={changes()}>{(p) => <li><code>{p}</code></li>}</For>
                        </ul>
                      </details>
                    </div>
                    <button onClick={() => setConfirming(false)}>Назад</button>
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
  const label = () => `Тема: ${THEME_NAMES[theme()].toLowerCase()}. Переключить`;
  return (
    <div class="prefs">
      <button class="icon-btn" title={label()} aria-label={label()} onClick={cycleTheme}>
        <Icon name={theme()} />
      </button>
      <button onClick={props.onLogout}>Выйти</button>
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
                <span class="grow">{PAGES[p]}</span>
                <Mark page={p} />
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
              <Mark page={p} />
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
        <h1>stationd</h1>
        <p class="hint">Пароль задан в файле на колонке.</p>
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
