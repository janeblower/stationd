import { createSignal, createStore, For, Show, onSettled, snapshot } from "solid-js";
import "./system.css";
import { api } from "./api.js";
import { Actions } from "./create.jsx";
import { Modal, ask, say } from "./dialog.jsx";
import { Check, Pick, Text } from "./fields.jsx";
import { Limits } from "./limits.jsx";
import { all } from "./model.js";
import { href, route } from "./nav.js";
import { addDefaultRoute, routeTitle, routesWith } from "./router.jsx";
import { AliceSummary, CheckProvider, freshProvider, KIND_HINTS, KINDS, KindFields, providerProblem, withProvider } from "./speechkinds.jsx";
import { cfg, edit, keys, kindOf, newKeys, providerNames, put, setNewKeys, setPath } from "./state.js";

const STAGES = [
  ["stt", "Слух", "hear"],
  ["router", "Маршрут", "route"],
  ["llm", "Модель", "model"],
  ["tts", "Голос", "voice"],
];
const routesOf = (stage) => (stage === "router" ? (cfg.router?.backends ?? []) : (cfg[stage] ?? []));

/** Stages whose routes name provider `name`; `spare` when only a fallback route does. */
const usedIn = (name) =>
  STAGES.map(([stage, label, color]) => ({ label, color, at: routesOf(stage).findIndex((r) => r.provider === name) }))
    .filter((u) => u.at >= 0)
    .map((u) => ({ ...u, spare: u.at > 0 }));

const money = (v) => (typeof v === "number" ? `$${v.toFixed(2)}` : "—");
// The host says which service it is; the full address is in the fields.
const address = (p) => {
  const a = p?.base_url ?? p?.address ?? p?.url ?? p?.connection ?? "";
  try {
    return new URL(a).host || a;
  } catch {
    return a;
  }
};

/** A setter for `path` under `obj`; `keep` stores an empty string instead of removing it. */
const setter = (write) => (path, keep) => (v) =>
  write((obj) => {
    if (!keep) return void setPath(obj, path, v);
    const ks = path.split(".");
    const last = ks.pop();
    ks.reduce((o, k) => (o[k] ??= {}), obj)[last] = v;
  });

export function Providers(props) {
  const [adding, setAdding] = createSignal(false);
  const [balances, setBalances] = createSignal({});
  const [speech, setSpeech] = createSignal({});
  const [busy, setBusy] = createSignal(false);
  const loadBalances = async () => {
    const status = await (await api("/api/status")).json();
    setBalances(Object.fromEntries((status.balances ?? []).map((b) => [b.provider, b])));
  };
  onSettled(() => {
    props.guard(loadBalances);
  });
  const check = () =>
    props.guard(async () => {
      setBusy(true);
      try {
        const [, health] = await Promise.all([
          loadBalances(),
          api("/api/speech/health", { config: snapshot(cfg) }).then((r) => r.json()),
        ]);
        setSpeech(health.providers);
      } finally {
        setBusy(false);
      }
    });
  const selected = () => (providerNames().includes(route().rest[0]) ? route().rest[0] : null);

  return (
    <section>
      <div class="head">
        <h1>Провайдеры</h1>
        <button disabled={busy()} onClick={check}>
          {busy() ? "Проверяю…" : "Проверить связь и балансы"}
        </button>
        <button class="primary" onClick={() => setAdding(true)}>
          + Добавить
        </button>
      </div>
      <Show when={!providerNames().length}>
        <p class="card hint">Провайдеров нет.</p>
      </Show>
      <Show when={!Object.values(cfg.providers ?? {}).some((p) => kindOf(p) === "alice")}>
        <div class="card bar">
          <div class="grow">
            <b>Алиса Яндекса</b>
            <p class="hint">{KIND_HINTS.alice}</p>
          </div>
          <button onClick={() => edit((c) => void ((c.providers ??= {}).alice = freshProvider("alice")))}>Добавить выключенной</button>
        </div>
      </Show>
      <div class="pgrid">
        <For each={providerNames()}>
          {(n) => {
            const info = { name: n, balance: () => balances()[n], health: () => speech()[n] };
            return (
              <Show when={selected() === n} fallback={<ProviderCard {...info} />}>
                <ProviderEditor {...info} />
              </Show>
            );
          }}
        </For>
      </div>
      <Show when={adding()}>
        <ProviderDialog onClose={() => setAdding(false)} />
      </Show>
    </section>
  );
}

function Stages(props) {
  return (
    <Show when={usedIn(props.name).length} fallback={<span class="hint">нигде не используется</span>}>
      <div class="stage-chips">
        <For each={usedIn(props.name)}>
          {(u) => (
            <span class={["stage-chip", u.color]}>
              <span class="dot" />
              {u.label}
              {u.spare ? ", запасной" : ""}
            </span>
          )}
        </For>
      </div>
    </Show>
  );
}

function Balance(props) {
  const b = () => props.balance();
  const p = () => cfg.providers[props.name];
  return (
    <Show
      when={b()}
      fallback={
        <Show when={kindOf(p()) === "openai" && !p()?.balance_check}>
          <span class="hint">баланс не проверяется</span>
        </Show>
      }
    >
      <div class={["money", { big: props.big }]}>
        <Show when={!b().error} fallback={<span class="bad" title={b().error}>баланс не узнать</span>}>
          {money(b().balance)}
        </Show>
        <Show when={b().limits?.period_end}>
          <span class="hint"> до {new Date(b().limits.period_end).toLocaleDateString("ru-RU")}</span>
        </Show>
      </div>
      <Limits limits={b().limits} />
    </Show>
  );
}

function Health(props) {
  const h = () => props.health();
  return (
    <Show when={h()}>
      <span class={["state", { bad: !h().ok }]}>
        <span class={["dot", h().ok ? "ok" : "bad"]} />
        <span class="why">{h().ok ? h().detail || "на связи" : h().error}</span>
      </span>
    </Show>
  );
}

function ProviderCard(props) {
  const p = () => cfg.providers[props.name];
  return (
    <a class="card pcard" href={href("providers", props.name)}>
      <div>
        <b class="pname">{props.name}</b>
        <div class="hint ell">
          {KINDS[kindOf(p())] ?? kindOf(p())}
          {address(p()) ? ` · ${address(p())}` : ""}
        </div>
      </div>
      <Balance name={props.name} balance={props.balance} />
      <Health health={props.health} />
      <Stages name={props.name} />
    </a>
  );
}

const DEFAULT_SOURCES = ["tavily", "model"];
const findSkill = (plugin, id) => all(cfg, "skills").find((s) => s.plugin === plugin && s.id === id);

/** The ways Alice can be used, each with its state and where it is switched. */
function AliceUses(props) {
  const at = (list) => (list ?? []).findIndex((r) => r.provider === props.name);
  const chain = (list, first, spare) => {
    const i = at(list);
    return i < 0 ? null : i === 0 ? first : spare;
  };
  const search = () => {
    const s = findSkill("search", "search");
    const k = (s?.settings?.backends ?? DEFAULT_SOURCES).indexOf("alice");
    if (k < 0) return null;
    if (s && !s.enabled) return { off: true, text: "в источниках, но навык «Поиск в интернете» выключен" };
    return k === 0 ? "ищет первой, остальные — если она не ответила" : `источник №${k + 1}: если предыдущие не ответили`;
  };
  const ask = () => {
    const s = findSkill("search", "alice");
    if (s && !s.enabled) return { off: true, text: "навык «Спросить Алису» выключен" };
    if (!cfg.router) return "маршрутизатора нет: инструмент ask_alice модель получает всегда";
    const routes = routesWith("alice");
    if (!routes.length) return null;
    const ruled = (cfg.router.rules ?? []).some((r) => routes.includes(r.route));
    return `маршрут ${routes.map((r) => `«${routeTitle(r)}»`).join(", ")}${ruled ? "; «спроси у Алисы …» попадает туда правилом" : ""}`;
  };
  const addRoute = () =>
    edit((c) => {
      addDefaultRoute(c, "alice");
      const r = c.router.routes.alice;
      if (r.skills && !r.skills.includes("alice")) r.skills.push("alice");
    });
  const firstOn = () => {
    const routes = Object.entries(cfg.router?.routes ?? {}).filter(([, r]) => r.alice_first);
    return routes.length ? routes.map(([n]) => `«${routeTitle(n)}»`).join(", ") : null;
  };
  const tts = () => cfg.tts?.[at(cfg.tts)];
  const uses = () => [
    { title: "Слух", state: chain(cfg.stt, "распознаёт речь первой", "запасное распознавание"), where: ["path", "hear"], place: "Путь фразы → Слух" },
    {
      title: "Главная модель",
      state: chain(cfg.llm, "отвечает первой: модель-маршрутизатор пропускается, отказы уходят следующей модели", "запасная модель без инструментов"),
      where: ["path", "model"],
      place: "Путь фразы → Модель",
    },
    { title: "Первая на маршрутах", state: firstOn(), where: ["path", "route"], place: "Путь фразы → Маршрут" },
    { title: "Голос", state: tts() && `голос «${tts().name}» в цепочке синтеза`, where: ["path", "voice"], place: "Путь фразы → Голос" },
    { title: "Источник поиска", state: search(), where: ["skills", "skill", "search", "search"], place: "Навыки → Поиск в интернете" },
    { title: "«Спросить Алису»", state: ask(), where: ["path", "route"], place: "Путь фразы → Маршрут", none: "ни в одном маршруте: модель не может спросить Алису", add: cfg.router && !routesWith("alice").length },
  ];
  return (
    <div class="f">
      <span>Где используется Алиса</span>
      <Show when={!props.on}>
        <p class="hint">Провайдер выключен: всё ниже пропускается, пока его не включить.</p>
      </Show>
      <ul class="uses">
        <For each={uses()}>
          {(u) => {
            const text = () => (typeof u.state === "string" ? u.state : u.state?.text ?? u.none ?? "не используется");
            const on = () => typeof u.state === "string";
            return (
              <li>
                <span class={["dot", on() && props.on ? "ok" : "off"]} />
                <div class="grow">
                  <b>{u.title}</b>
                  <div class="hint">{text()}</div>
                </div>
                <div class="where">
                  <Show when={u.add}>
                    <button type="button" class="small" onClick={addRoute}>
                      Добавить маршрут
                    </button>
                  </Show>
                  <a href={href(...u.where)}>{u.place}</a>
                </div>
              </li>
            );
          }}
        </For>
      </ul>
    </div>
  );
}

function ProviderEditor(props) {
  const n = props.name;
  const p = () => cfg.providers[n];
  const openai = () => kindOf(p()) === "openai";
  const used = () => usedIn(n).length > 0;
  const set = setter((f) => edit((s) => f(s.providers[n])));
  const [replacing, setReplacing] = createSignal(false);
  let keyBox;
  const replace = () => {
    setReplacing(true);
    queueMicrotask(() => keyBox?.querySelector("input")?.focus());
  };
  const remove = async () => {
    const yes = await ask({
      title: `Удалить провайдера «${n}»?`,
      text: "Файл ключа на колонке останется. Удаление вступит в силу после сохранения.",
      action: "Удалить",
    });
    if (!yes) return;
    setNewKeys((k) => void delete k[n]);
    edit((s) => void delete s.providers[n]);
  };
  return (
    <section class="card pedit" aria-labelledby="prov-h">
      <div class="pside">
        <div class="bar">
          <div class="grow">
            <h2 id="prov-h">{n}</h2>
            <div class="hint">{KINDS[kindOf(p())] ?? kindOf(p())}</div>
          </div>
          <a class="close" href={href("providers")} aria-label="Закрыть">
            <svg class="icon" viewBox="0 0 24 24" aria-hidden="true">
              <path d="M6 6l12 12M18 6L6 18" />
            </svg>
          </a>
        </div>
        <Show when={kindOf(p()) === "alice"}>
          <AliceSummary value={p()} />
        </Show>
        <Balance name={n} balance={props.balance} big />
        <Health health={props.health} />
        <Show when={kindOf(p()) === "alice"} fallback={<Stages name={n} />}>
          <AliceUses name={n} on={!!p()?.enabled} />
        </Show>
      </div>
      <div class="pfields">
        <div class="grid">
          <KindFields value={p()} set={set} error={providerProblem(p())} />
          <Show when={openai()}>
            <Text class="wide" label="Файл ключа" value={p()?.key_file} onValue={set("key_file")} />
            <Show
              when={replacing() || newKeys[n]}
              fallback={
                <div class="f wide">
                  <span>Ключ</span>
                  <div class="bar">
                    <span class={["badge", keys[n] ? "ok" : "bad"]}>{keys[n] ? "задан" : "нет ключа"}</span>
                    <button type="button" class="small" onClick={replace}>
                      {keys[n] ? "Заменить" : "Задать"}
                    </button>
                  </div>
                </div>
              }
            >
              <div class="f wide" ref={keyBox}>
                <Text
                  type="password"
                  label="Новый ключ"
                  placeholder="не менять"
                  value={newKeys[n]}
                  onValue={(v) => setNewKeys((k) => void put(k, n, v.trim()))}
                />
                <span class="hint">Запишется в файл на колонке при сохранении и сюда не вернётся.</span>
              </div>
            </Show>
            <Text
              class="wide"
              label="Путь решений маршрутизатора"
              placeholder="известен для OpenRouter и CommandCode"
              value={p()?.decisions_path}
              onValue={set("decisions_path")}
            />
            <Check
              class="wide"
              label="Держать соединение открытым"
              value={p()?.keep_warm !== false}
              onValue={(on) => edit((s) => put(s.providers[n], "keep_warm", on ? undefined : false))}
            />
          </Show>
          <CheckProvider name={n} config={() => snapshot(cfg)} />
        </div>
        <div class="bar end">
          <Show when={used()}>
            <span class="hint grow">Чтобы удалить, уберите его из Пути фразы.</span>
          </Show>
          <button class="ghost danger" disabled={used()} onClick={remove}>
            Удалить…
          </button>
        </div>
      </div>
    </section>
  );
}

function ProviderDialog(props) {
  const [name, setName] = createSignal("");
  const [key, setKey] = createSignal("");
  const [draft, setDraft] = createStore(freshProvider("openai", ""));
  const [tried, setTried] = createSignal(false);
  const kind = () => kindOf(draft);
  const set = setter(setDraft);
  const pickKind = (k) => setDraft((d) => {
    for (const field of Object.keys(d)) delete d[field];
    Object.assign(d, freshProvider(k, name().trim()));
  });
  const nameError = () => {
    const n = name().trim();
    if (!n) return "Нужно имя.";
    if (!/^[A-Za-z0-9_.-]+$/.test(n)) return "Имя — латиница, цифры, точка, дефис и _: из него получается имя файла ключа.";
    return cfg.providers?.[n] ? `Провайдер «${n}» уже есть.` : "";
  };
  const provider = () => {
    const p = structuredClone(snapshot(draft));
    if (kind() === "openai") p.key_file = `keys/${name().trim()}`;
    return p;
  };
  const add = (e) => {
    e.preventDefault();
    setTried(true);
    if (nameError() || providerProblem(draft)) return;
    const n = name().trim();
    edit((s) => {
      s.providers ??= {};
      s.providers[n] = provider();
    });
    if (kind() === "openai" && key().trim()) setNewKeys((k) => void put(k, n, key().trim()));
    say({ text: `Провайдер «${n}» добавлен. Его можно выбрать в Пути фразы.` });
    props.onClose();
  };
  return (
    <Modal title="Новый провайдер" onClose={props.onClose}>
      <form class="mform" onSubmit={add}>
        <div class="grid">
          <Pick class="wide" label="Вид" options={Object.keys(KINDS)} labels={KINDS} value={kind()} onValue={pickKind} />
          <p class="hint wide">{KIND_HINTS[kind()]}</p>
          <Text label="Имя" placeholder={kind() === "openai" ? "openrouter" : kind()} value={name()} error={tried() && nameError()} onValue={setName} />
          <KindFields value={draft} set={set} error={tried() && providerProblem(draft)} />
          <Show when={kind() === "openai"}>
            <Text type="password" label="Ключ" placeholder="можно задать позже" value={key()} onValue={setKey} />
            <p class="hint wide">Ключ запишется в файл на колонке при сохранении и сюда не вернётся.</p>
          </Show>
          <Show when={kind() !== "openai" && !nameError() && !providerProblem(draft)}>
            <CheckProvider name={name().trim()} config={() => withProvider(name().trim(), provider())} />
          </Show>
        </div>
        <Actions onClose={props.onClose} />
      </form>
    </Modal>
  );
}
