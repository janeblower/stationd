import type { JSX } from "@solidjs/web";
import { createSignal, For, Match, onSettled, Show, Switch } from "solid-js";
import { api, errorMessage, errorStatus, online, setSignedIn, signedIn } from "./api.ts";
import { ask, AskHost, ErrorText, say, Toast, useAction } from "./dialog.tsx";
import { HomePage } from "./home.tsx";
import { ModelsPage } from "./models.tsx";
import { MorePage, moreTitle } from "./more/index.tsx";
import type { TabId } from "./nav.ts";
import { parseHash, route, setRoute, TAB_IDS, TABS } from "./nav.ts";
import { SkillsPage } from "./skills.tsx";
import { dropUnsaved, hasUnsaved, home, loadConfig, loadHome, saved } from "./state.ts";

const POLL_MS = 5000;

const ICONS: Record<TabId, () => JSX.Element> = {
  home: () => <path d="M4 11l8-7 8 7v9h-5v-6H9v6H4z" />,
  models: () => <path d="M7 18a4 4 0 0 1-.6-8A6 6 0 0 1 18 9a4.5 4.5 0 0 1-.5 9z" />,
  skills: () => <path d="M12 3l2.2 5.3L20 9l-4.4 3.8L17 19l-5-3-5 3 1.4-6.2L4 9l5.8-.7z" />,
  more: () => <path d="M4 7h9M17 7h3M4 17h3M11 17h9M15 5v4M9 15v4" />,
};

const Logo = (): JSX.Element => (
  <svg class="logo" viewBox="0 0 22 22" aria-hidden="true">
    <circle cx="11" cy="11" r="9" />
    <circle cx="11" cy="11" r="3.2" />
  </svg>
);

const problemsOf = (tab: TabId): number =>
  tab === "home" ? 0 : (home()?.problems.filter((p) => p.fix && parseHash(p.fix.go).tab === tab).length ?? 0);

const title = (): string => (route().tab === "more" ? moreTitle(route().rest) : TABS[route().tab]);

function Tabs(props: { class: string }): JSX.Element {
  return (
    <nav class={props.class} aria-label="Разделы">
      <For each={TAB_IDS}>
        {(tab) => (
          <a href={`#${tab}`} aria-current={route().tab === tab ? "page" : undefined}>
            <svg class="icon" viewBox="0 0 24 24" aria-hidden="true">
              {ICONS[tab]()}
            </svg>
            <span>{TABS[tab]}</span>
            <Show when={problemsOf(tab)}>
              {(n) => (
                <span class="n" title="Требует внимания">
                  {n()}
                </span>
              )}
            </Show>
          </a>
        )}
      </For>
    </nav>
  );
}

function Live(): JSX.Element {
  return (
    <span class={["live", online() ? "on" : "off"]} role="status">
      <span class="dot" />
      {online() ? "На связи" : "Нет связи"}
    </span>
  );
}

let shownHash = location.hash;

// The files of one folder share their edits, so only a change before that part leaves a form.
const formOf = (hash: string): string => {
  const { tab, rest } = parseHash(hash);
  return [tab, ...rest.slice(0, 2)].join("/");
};

async function showPage(): Promise<void> {
  const { hash } = location;
  if (hasUnsaved() && formOf(hash) !== formOf(shownHash)) {
    history.replaceState(null, "", shownHash || "#home");
    if (!(await ask({ title: "Уйти без сохранения?", text: "Правки на этой странице пропадут.", action: "Уйти" }))) {
      return;
    }
    dropUnsaved();
    location.hash = hash;
    return;
  }
  const next = parseHash(hash);
  // A signal reads back its old value until the next flush, hence `next` below.
  const same = next.tab === route().tab && next.rest[0] === route().rest[0];
  shownHash = hash;
  setRoute(next);
  if (!same) {
    window.scrollTo(0, 0);
  }
}

export function App(): JSX.Element {
  const [failed, setFailed] = createSignal("");
  const load = async (): Promise<void> => {
    try {
      await Promise.all([loadConfig(), loadHome()]);
      setFailed("");
    } catch (error) {
      setFailed(errorStatus(error) === 401 ? "" : errorMessage(error));
    }
  };
  onSettled(() => {
    addEventListener("hashchange", () => void showPage());
    addEventListener("beforeunload", (e) => {
      if (hasUnsaved()) {
        e.preventDefault();
      }
    });
    void showPage();
    void load();
    // A missed poll shows as «Нет связи», the next one catches up.
    setInterval(() => {
      if (!document.hidden && signedIn()) {
        void (saved() ? loadHome().catch(() => {}) : load());
      }
    }, POLL_MS);
  });

  return (
    <Switch>
      <Match when={!signedIn()}>
        <Login
          onDone={() => {
            setSignedIn(true);
            void load();
          }}
        />
      </Match>
      <Match when={!saved() || !home()}>
        <p class="center" role="status">
          {failed() || "Загрузка…"}
        </p>
      </Match>
      <Match when={true}>
        <div class="app">
          <aside class="side">
            <a class="brand" href="#home">
              <Logo />
              stationd
            </a>
            <Tabs class="tabs" />
            <div class="foot">
              <Live />
            </div>
          </aside>
          <main>
            <header class="top">
              <b class="grow">{title()}</b>
              <Live />
            </header>
            <div class="body">
              <Switch>
                <Match when={route().tab === "home"}>
                  <HomePage />
                </Match>
                <Match when={route().tab === "models"}>
                  <ModelsPage />
                </Match>
                <Match when={route().tab === "skills"}>
                  <SkillsPage />
                </Match>
                <Match when={route().tab === "more"}>
                  <MorePage />
                </Match>
              </Switch>
            </div>
          </main>
        </div>
        <Tabs class="tabbar" />
        <AskHost />
        <Toast />
      </Match>
    </Switch>
  );
}

function Login(props: { onDone: () => void }): JSX.Element {
  const [password, setPassword] = createSignal("");
  const { busy, error, run } = useAction();
  const submit = (e: SubmitEvent): void => {
    e.preventDefault();
    void run(async () => {
      await api("/api/login", { password: password().trim() });
      say(null);
      props.onDone();
    });
  };
  return (
    <div class="login">
      <form class="card" onSubmit={submit}>
        <Logo />
        <h1>Вход в панель</h1>
        <p class="hint">Пароль напечатал установщик. Он же лежит на колонке, в файле keys/ui-password.</p>
        <input
          type="password"
          placeholder="Пароль"
          aria-label="Пароль"
          autocomplete="current-password"
          value={password()}
          onInput={(e) => setPassword(e.currentTarget.value)}
        />
        <button type="submit" class="primary" disabled={busy() || !password().trim()}>
          Войти
        </button>
        <ErrorText error={error()} />
      </form>
    </div>
  );
}
