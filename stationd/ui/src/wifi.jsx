import { createSignal, For, Show, onCleanup, onSettled } from "solid-js";
import { api } from "./api.js";
import { ErrorText, Modal, ask, say, useAction } from "./dialog.jsx";
import { Check, Num, Text } from "./fields.jsx";

const POLL_MS = 3000;
const MODES = { client: "Клиент сети", trying: "Переключение…", setup: "Точка настройки" };

// A switch cuts the panel off for up to a minute: the page keeps polling and catches up.
export function Wifi(props) {
  const [view, setView] = createSignal();
  const [seen, setSeen] = createSignal();
  const [editing, setEditing] = createSignal(null);
  const [scanning, setScanning] = createSignal(false);
  const load = () =>
    api("/api/wifi")
      .then((r) => r.json())
      .then(setView, (e) => setView((v) => v ?? { error: e.message }));
  onSettled(load);
  const timer = setInterval(load, POLL_MS);
  onCleanup(() => clearInterval(timer));
  const busy = () => view()?.state?.mode !== "client";
  const change = (body) =>
    props.guard(async () => {
      await api("/api/wifi/change", body);
      say({ text: body.connect || body.action === "connect" ? "Переключаюсь; если не выйдет за минуту — вернусь" : "Принято" });
      load();
    });
  const scan = () =>
    props.guard(async () => {
      setScanning(true);
      try {
        setSeen((await (await api("/api/wifi/scan", {})).json()).seen);
      } finally {
        setScanning(false);
      }
    });
  const remove = async (n) => {
    if (!(await ask({ title: `Удалить «${n.ssid}»?`, text: n.current ? "Колонка сейчас в этой сети: она перейдёт на другую известную, а если не выйдет — сеть вернётся." : "", action: "Удалить" }))) return;
    change({ action: "remove", id: n.id });
  };
  const setup = async () => {
    const up = view()?.state?.mode === "setup";
    if (!up && !(await ask({ title: "Поднять точку настройки?", text: "Колонка уйдёт из сети, и эта панель станет недоступна, пока точку не выключат или не выберут сеть на её странице.", action: "Поднять" }))) return;
    props.guard(async () => {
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
          <Show when={!v().error} fallback={<p class="alert bad">{v().error}</p>}>
            <div class="grid">
              <section class="card">
                <h2>Подключение</h2>
                <p>
                  <b>{v().status?.ssid ?? "нет"}</b>
                  <Show when={v().signal != null}> · {v().signal} дБм</Show>
                  <Show when={v().status?.ip}> · {v().status.ip}</Show>
                </p>
                <p class="hint">
                  {MODES[v().state.mode]} · {v().status?.state ?? "wpa_supplicant не отвечает"}
                </p>
                <Show when={v().state.note}>
                  <p class="hint">{v().state.note}</p>
                </Show>
              </section>
              <section class="card">
                <h2>Точка настройки</h2>
                <p>
                  <b>{v().setup.ssid}</b> · пароль <code>{v().setup.password}</code>
                </p>
                <p class="hint">
                  Поднимается сама, если известных сетей нет 3 минуты, или по кнопке «действие», зажатой 5 секунд. Пароль
                  виден и на табло. Страница настройки — http://{v().setup.address}/
                </p>
                <div class="bar">
                  <button onClick={setup} disabled={v().state.mode === "trying"}>
                    {v().state.mode === "setup" ? "Выключить точку" : "Поднять точку"}
                  </button>
                </div>
              </section>
            </div>
            <section class="card">
              <h2>Известные сети</h2>
              <For each={v().networks} fallback={<p class="hint">Нет ни одной</p>}>
                {(n) => (
                  <div class="bar">
                    <span class="grow">
                      <b>{n.ssid}</b>
                      <Show when={n.bssid}> · {n.bssid}</Show> · приоритет {n.priority}
                      <Show when={n.current}> · сейчас</Show>
                      <Show when={n.disabled}> · выключена</Show>
                    </span>
                    <button class="ghost" disabled={busy() || n.current} onClick={() => change({ action: "connect", id: n.id })}>
                      Подключиться
                    </button>
                    <button class="ghost" disabled={busy()} onClick={() => setEditing({ id: n.id, ssid: n.ssid, priority: n.priority })}>
                      Изменить
                    </button>
                    <button class="ghost" disabled={busy()} onClick={() => remove(n)}>
                      Удалить
                    </button>
                  </div>
                )}
              </For>
              <div class="bar">
                <button disabled={busy()} onClick={() => setEditing({ ssid: "", connect: true })}>
                  Добавить сеть
                </button>
                <button disabled={busy() || scanning()} onClick={scan}>
                  {scanning() ? "Ищу…" : "Найти сети"}
                </button>
              </div>
              <Show when={seen()}>
                <For each={seen()} fallback={<p class="hint">Ничего не слышно</p>}>
                  {(s) => (
                    <div class="bar">
                      <span class="grow">
                        {s.ssid} · {s.signal} дБм · {s.freq} МГц{s.secured ? "" : " · открытая"}
                      </span>
                      <button class="ghost" disabled={busy()} onClick={() => setEditing({ ssid: s.ssid, connect: true })}>
                        Добавить
                      </button>
                    </div>
                  )}
                </For>
              </Show>
            </section>
          </Show>
        )}
      </Show>
      <Show when={editing()} keyed>
        {(e) => <Edit network={e} guard={props.guard} onClose={() => setEditing(null)} onDone={load} />}
      </Show>
    </section>
  );
}

function Edit(props) {
  const known = props.network.id != null;
  const [ssid, setSsid] = createSignal(props.network.ssid);
  const [password, setPassword] = createSignal("");
  const [priority, setPriority] = createSignal(props.network.priority);
  const [connect, setConnect] = createSignal(!!props.network.connect);
  const { busy, error, run } = useAction(props.guard);
  const save = () =>
    run(async () => {
      const body = { action: "save", ssid: ssid().trim(), connect: connect() };
      if (known) body.id = props.network.id;
      // Left empty on a known network: its password stays.
      if (!known || password()) body.password = password();
      if (priority() != null) body.priority = priority();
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
        <button type="button" class="primary" disabled={busy() || !ssid().trim()} onClick={save}>
          Сохранить
        </button>
      </div>
    </Modal>
  );
}
