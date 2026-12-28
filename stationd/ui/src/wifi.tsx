import type { JSX } from "@solidjs/web";
import { createSignal, For, Show, onCleanup, onSettled } from "solid-js";
import { api, apiJson, errorMessage } from "./api.ts";
import { Ico } from "./chains.tsx";
import { ErrorText, Modal, ask, say, useAction } from "./dialog.tsx";
import { Check, Num, Text } from "./fields.tsx";
import type { GuardFn, WifiChangeRequest, WifiKnownNetwork, WifiMode, WifiScanResponse, WifiSeenNetwork, WifiView } from "./types.ts";

const POLL_MS = 3000;
const MODES: Record<WifiMode, string> = { client: "Клиент сети", trying: "Переключение…", setup: "Точка настройки" };
const D = {
  connect: "M10 17l5-5-5-5M15 12H3M14 4h5a1 1 0 0 1 1 1v14a1 1 0 0 1-1 1h-5",
  edit: "M4 20h4L19 9l-4-4L4 16zM13 7l4 4",
  remove: "M4 7h16M10 11v6M14 11v6M6 7l1 13h10l1-13M9 7V4h6v3",
  add: "M12 5v14M5 12h14",
  help: "M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18zM9.5 9.5a2.5 2.5 0 1 1 3.5 2.3c-.6.3-1 .9-1 1.6v.6M12 17h.01",
} as const;
const ARCS: ReadonlyArray<string> = ["M12 19.5h.01", "M9 16a5 5 0 0 1 6 0", "M5.5 12.5a10 10 0 0 1 13 0", "M2 9a15 15 0 0 1 20 0"];

const band = (freq: number): string => (freq >= 5925 ? "6 ГГц" : freq >= 4900 ? "5 ГГц" : "2,4 ГГц");

// Quality is a percent from the backend: a quarter of it per bar.
function Bars(props: { quality: number; signal: number }): JSX.Element {
  const on = (): number => Math.max(1, Math.ceil(props.quality / 25));
  const label = (): string => `Качество ${props.quality}%, ${props.signal} дБм`;
  return (
    <span class="wbars" role="img" aria-label={label()} title={label()}>
      <svg class="icon" viewBox="0 0 24 24" aria-hidden="true">
        <For each={ARCS}>{(d, i) => <path d={d} class={i() < on() ? undefined : "off"} />}</For>
      </svg>
    </span>
  );
}

function Lock(props: { secured: boolean }): JSX.Element {
  const label = (): string => (props.secured ? "С паролем" : "Открытая");
  return (
    <span class={props.secured ? "wlock ok" : "wlock warn"} role="img" aria-label={label()} title={label()}>
      <Ico d={props.secured ? "M6 11h12v9H6zM8 11V8a4 4 0 0 1 8 0v3" : "M6 11h12v9H6zM8 11V8a4 4 0 0 1 7.7-1.5"} />
    </span>
  );
}

type IconButtonProps = {
  class?: string;
  label: string;
  d: string;
  disabled?: boolean;
  onClick: () => void;
};

const IconButton = (props: IconButtonProps): JSX.Element => (
  <button
    type="button"
    class={`ghost icon-btn ${props.class ?? ""}`}
    aria-label={props.label}
    title={props.label}
    disabled={props.disabled}
    onClick={props.onClick}
  >
    <Ico d={props.d} />
  </button>
);

// A popover closes itself on a click elsewhere and on Esc; scrolling would leave it adrift.
function placeHelp(e: ToggleEvent & { currentTarget: HTMLDivElement }): void {
  if (e.newState !== "open") {
    return;
  }
  const pop = e.currentTarget;
  const trigger = document.querySelector(`[popovertarget="${pop.id}"]`);
  if (!trigger) {
    return;
  }
  const r = trigger.getBoundingClientRect();
  pop.style.bottom = `${innerHeight - r.top + 6}px`;
  pop.style.right = `${Math.max(8, innerWidth - r.right)}px`;
  addEventListener("scroll", () => pop.hidePopover(), { once: true, capture: true });
}

type EditNetwork = {
  id?: number;
  ssid: string;
  priority?: number;
  connect?: boolean;
};

type WifiState = WifiView | { error: string };

function isWifiError(v: WifiState): v is { error: string } {
  return typeof v.error === "string" && v.error.length > 0;
}

// A switch cuts the panel off for up to a minute: the page keeps polling and catches up.
export function Wifi(props: { guard: GuardFn }): JSX.Element {
  const [view, setView] = createSignal<WifiState | undefined>(undefined);
  const [seen, setSeen] = createSignal<Array<WifiSeenNetwork> | undefined>(undefined);
  const [editing, setEditing] = createSignal<EditNetwork | null>(null);
  const [scanning, setScanning] = createSignal(false);
  const load = (): void => {
    void apiJson<WifiView>("/api/wifi").then(
      (data) => setView(data),
      (error: unknown) => setView((v) => v ?? { error: errorMessage(error) }),
    );
  };
  onSettled(load);
  const timer = setInterval(load, POLL_MS);
  onCleanup(() => clearInterval(timer));
  const currentView = (): WifiView | undefined => {
    const v = view();
    return v && !isWifiError(v) ? v : undefined;
  };
  const busy = (): boolean => currentView()?.state.mode !== "client";
  const change = (body: WifiChangeRequest): Promise<void> =>
    props.guard(async () => {
      await api("/api/wifi/change", body);
      say({
        text:
          (body.action === "save" && body.connect) || body.action === "connect"
            ? "Переключаюсь; если не выйдет за минуту — вернусь"
            : "Принято",
      });
      load();
    });
  const scan = (): Promise<void> =>
    props.guard(async () => {
      setScanning(true);
      try {
        setSeen((await apiJson<WifiScanResponse>("/api/wifi/scan", {})).seen);
      } finally {
        setScanning(false);
      }
    });
  const remove = async (n: WifiKnownNetwork): Promise<void> => {
    if (
      !(await ask({
        title: `Удалить «${n.ssid}»?`,
        text: n.current ? "Колонка сейчас в этой сети: она перейдёт на другую известную, а если не выйдет — сеть вернётся." : "",
        action: "Удалить",
      }))
    ) {
      return;
    }
    void change({ action: "remove", id: n.id });
  };
  const setup = async (): Promise<void> => {
    const up = currentView()?.state.mode === "setup";
    if (
      !up &&
      !(await ask({
        title: "Поднять точку настройки?",
        text: "Колонка уйдёт из сети, и эта панель станет недоступна, пока точку не выключат или не выберут сеть на её странице.",
        action: "Поднять",
      }))
    ) {
      return;
    }
    void props.guard(async () => {
      await api("/api/wifi/setup", {});
      load();
    });
  };

  return (
    <section>
      <div class="head">
        <h1>Wi-Fi</h1>
      </div>
      <Show when={view()} fallback={<p class="hint">Загрузка…</p>}>
        {(v) => (
          <Show when={currentView()} fallback={<p class="alert bad">{isWifiError(v()) ? v().error : ""}</p>}>
            {(w) => (
              <>
                <div class="grid">
                  <section class="card">
                    <h2>Подключение</h2>
                    <p class="wline">
                      <b>{w().status?.ssid ?? "нет"}</b>
                      <Show when={w().quality !== null && w().quality !== undefined}>
                        <Bars quality={w().quality ?? 0} signal={w().signal ?? 0} />
                      </Show>
                      <Show when={w().status?.ip}> · {w().status?.ip}</Show>
                    </p>
                    <p class="hint">
                      {MODES[w().state.mode]} · {w().status?.state ?? "wpa_supplicant не отвечает"}
                    </p>
                    <Show when={w().state.note}>
                      <p class="hint">{w().state.note}</p>
                    </Show>
                  </section>
                  <section class="card">
                    <h2>Точка настройки</h2>
                    <p>
                      <b>{w().setup.ssid}</b> · пароль <code>{w().setup.password}</code>
                    </p>
                    <div class="bar">
                      <button type="button" onClick={() => void setup()} disabled={w().state.mode === "trying"}>
                        {w().state.mode === "setup" ? "Выключить точку" : "Поднять точку"}
                      </button>
                      <span class="grow" />
                      <button type="button" class="ghost icon-btn" popovertarget="setup-help" aria-label="Подробнее" title="Подробнее">
                        <Ico d={D.help} />
                      </button>
                    </div>
                    <div id="setup-help" class="wifi-help" popover onToggle={placeHelp}>
                      Поднимается сама, если известных сетей нет 3 минуты, или по кнопке «действие», зажатой 5 секунд. Пароль виден и на
                      табло. Страница настройки — http://{w().setup.address}/
                    </div>
                  </section>
                </div>
                <section class="card">
                  <h2>Известные сети</h2>
                  <For each={w().networks} fallback={<p class="hint">Нет ни одной</p>}>
                    {(n) => (
                      <div class="bar">
                        <span class="grow wline">
                          <Lock secured={n.secured} />
                          <b>{n.ssid}</b>
                          <span class="badge" role="img" title={`Приоритет ${n.priority}`} aria-label={`Приоритет ${n.priority}`}>
                            {n.priority}
                          </span>
                          <Show when={n.bssid}>
                            <span class="hint">{n.bssid}</span>
                          </Show>
                          <Show when={n.current}>
                            <span class="badge ok">сейчас</span>
                          </Show>
                          <Show when={n.disabled}>
                            <span class="badge">выключена</span>
                          </Show>
                        </span>
                        <IconButton
                          label="Подключиться"
                          d={D.connect}
                          disabled={busy() || n.current}
                          onClick={() => void change({ action: "connect", id: n.id })}
                        />
                        <IconButton
                          label="Изменить"
                          d={D.edit}
                          disabled={busy()}
                          onClick={() => setEditing({ id: n.id, ssid: n.ssid, priority: n.priority })}
                        />
                        <IconButton label="Удалить" class="danger" d={D.remove} disabled={busy()} onClick={() => void remove(n)} />
                      </div>
                    )}
                  </For>
                  <div class="bar">
                    <button type="button" disabled={busy()} onClick={() => setEditing({ ssid: "", connect: true })}>
                      Добавить сеть
                    </button>
                    <button type="button" disabled={busy() || scanning()} onClick={() => void scan()}>
                      {scanning() ? "Ищу…" : "Найти сети"}
                    </button>
                  </div>
                  <Show when={seen()}>
                    {(list) => (
                      <For each={list()} fallback={<p class="hint">Ничего не слышно</p>}>
                        {(s) => (
                          <div class="bar">
                            <span class="grow wline">
                              <Bars quality={s.quality} signal={s.signal} />
                              {s.ssid}
                              <span class="badge" title={`${s.freq} МГц`}>
                                {band(s.freq)}
                              </span>
                              <Lock secured={s.secured} />
                            </span>
                            <IconButton
                              label={`Добавить «${s.ssid}»`}
                              d={D.add}
                              disabled={busy()}
                              onClick={() => setEditing({ ssid: s.ssid, connect: true })}
                            />
                          </div>
                        )}
                      </For>
                    )}
                  </Show>
                </section>
              </>
            )}
          </Show>
        )}
      </Show>
      <Show when={editing()} keyed>
        {(e) => <Edit network={e} guard={props.guard} onClose={() => setEditing(null)} onDone={load} />}
      </Show>
    </section>
  );
}

function Edit(props: { network: EditNetwork; guard: GuardFn; onClose: () => void; onDone: () => void }): JSX.Element {
  const known = props.network.id !== undefined;
  const [ssid, setSsid] = createSignal(props.network.ssid);
  const [password, setPassword] = createSignal("");
  const [priority, setPriority] = createSignal<number | undefined>(props.network.priority);
  const [connect, setConnect] = createSignal(Boolean(props.network.connect));
  const { busy, error, run } = useAction(props.guard);
  const save = (): Promise<void> =>
    run(async () => {
      const body: WifiChangeRequest = { action: "save", ssid: ssid().trim(), connect: connect() };
      if (known && props.network.id !== undefined) {
        body.id = props.network.id;
      }
      // Left empty on a known network: its password stays.
      if (!known || password()) {
        body.password = password();
      }
      const p = priority();
      if (p !== undefined) {
        body.priority = p;
      }
      await api("/api/wifi/change", body);
      say({ text: connect() ? "Переключаюсь; если не выйдет за минуту — вернусь" : "Принято" });
      props.onDone();
      props.onClose();
    });
  return (
    <Modal title={known ? `Сеть «${props.network.ssid}»` : "Новая сеть"} onClose={props.onClose}>
      <Text label="Имя сети" value={ssid()} onValue={setSsid} />
      <Text
        label={known ? "Новый пароль (пусто — не менять)" : "Пароль (пусто — открытая сеть)"}
        type="password"
        value={password()}
        onValue={setPassword}
      />
      <Num label="Приоритет" value={priority()} placeholder={known ? "" : "выше всех"} onValue={setPriority} />
      <Check label="Подключиться сейчас (вернусь, если не выйдет за минуту)" value={connect()} onValue={setConnect} />
      <ErrorText error={error()} />
      <div class="bar end">
        <span class="grow" />
        <button type="button" onClick={props.onClose}>
          Отменить
        </button>
        <button type="button" class="primary" disabled={busy() || !ssid().trim()} onClick={() => void save()}>
          Сохранить
        </button>
      </div>
    </Modal>
  );
}
