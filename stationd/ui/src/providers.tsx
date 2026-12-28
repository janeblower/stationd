import type { JSX } from "@solidjs/web";
import { createSignal, createStore, For, Show, onSettled, snapshot } from "solid-js";
import "./system.css";
import { apiJson } from "./api.ts";
import { Actions } from "./create.tsx";
import { Modal, ask, say } from "./dialog.tsx";
import { Check, Pick, Text } from "./fields.tsx";
import { Limits } from "./limits.tsx";
import { all } from "./model.ts";
import { href, route } from "./nav.ts";
import { addDefaultRoute, routeTitle, routesWith } from "./router.tsx";
import type { FieldSetter } from "./speechkinds.tsx";
import {
  AliceSummary,
  CheckProvider,
  KIND_HINTS,
  KIND_KEYS,
  KINDS,
  KindFields,
  freshProvider,
  providerProblem,
  withProvider,
} from "./speechkinds.tsx";
import { cfg, edit, keys, kindOf, newKeys, providerNames, put, setNewKeys, setPath } from "./state.ts";
import type {
  BalanceEntry,
  GuardFn,
  JsonValue,
  ProviderConfig,
  ProviderKind,
  SpeechHealthEntry,
  SpeechHealthResponse,
  StatusResponse,
} from "./types.ts";

type StageName = "stt" | "router" | "llm" | "tts";

const STAGES: ReadonlyArray<readonly [StageName, string, string]> = [
  ["stt", "Слух", "hear"],
  ["router", "Маршрут", "route"],
  ["llm", "Модель", "model"],
  ["tts", "Голос", "voice"],
];

const routesOf = (stage: StageName): ReadonlyArray<{ provider: string }> =>
  stage === "router" ? (cfg.router?.backends ?? []) : (cfg[stage] ?? []);

type StageUse = {
  label: string;
  color: string;
  at: number;
  spare: boolean;
};

/** Stages whose routes name provider `name`; `spare` when only a fallback route does. */
const usedIn = (name: string): Array<StageUse> =>
  STAGES.flatMap(([stage, label, color]) => {
    const at = routesOf(stage).findIndex((r) => r.provider === name);
    return at >= 0 ? [{ label, color, at, spare: at > 0 }] : [];
  });

const money = (v: number | undefined): string => (typeof v === "number" ? `$${v.toFixed(2)}` : "—");

// The host says which service it is; the full address is in the fields.
const address = (p: ProviderConfig | undefined): string => {
  const a = p?.base_url ?? p?.address ?? p?.url ?? p?.connection ?? "";
  try {
    return new URL(a).host || a;
  } catch {
    return a;
  }
};

/** A setter for `path` under `obj`; `keep` stores an empty string instead of removing it. */
function setter(write: (fn: (obj: ProviderConfig) => void) => void): FieldSetter {
  return (path, keep) => (v: JsonValue | undefined) =>
    write((obj) => {
      setPath(obj, path, v, Boolean(keep));
    });
}

const selectedProvider = (): string | null => {
  const rest = route().rest[0];
  return rest && providerNames().includes(rest) ? rest : null;
};

export function Providers(props: { guard: GuardFn }): JSX.Element {
  const [adding, setAdding] = createSignal(false);
  const [balances, setBalances] = createSignal<Record<string, BalanceEntry>>({});
  const [speech, setSpeech] = createSignal<Record<string, SpeechHealthEntry>>({});
  const [busy, setBusy] = createSignal(false);
  const loadBalances = async (): Promise<void> => {
    const status = await apiJson<StatusResponse>("/api/status");
    setBalances(Object.fromEntries((status.balances ?? []).map((b) => [b.provider, b])));
  };
  onSettled(() => {
    void props.guard(loadBalances);
  });
  const check = (): Promise<void> =>
    props.guard(async () => {
      setBusy(true);
      try {
        const [, health] = await Promise.all([
          loadBalances(),
          apiJson<SpeechHealthResponse>("/api/speech/health", { config: snapshot(cfg) }),
        ]);
        setSpeech(health.providers);
      } finally {
        setBusy(false);
      }
    });

  return (
    <section>
      <div class="head">
        <h1>Провайдеры</h1>
        <button type="button" disabled={busy()} onClick={() => void check()}>
          {busy() ? "Проверяю…" : "Проверить связь и балансы"}
        </button>
        <button type="button" class="primary" onClick={() => setAdding(true)}>
          + Добавить
        </button>
      </div>
      <Show when={providerNames().length === 0}>
        <p class="card hint">Провайдеров нет.</p>
      </Show>
      <Show when={!Object.values(cfg.providers ?? {}).some((p) => kindOf(p) === "alice")}>
        <div class="card bar">
          <div class="grow">
            <b>Алиса Яндекса</b>
            <p class="hint">{KIND_HINTS.alice}</p>
          </div>
          <button
            type="button"
            onClick={() =>
              edit((c) => {
                c.providers ??= {};
                c.providers.alice = freshProvider("alice");
              })
            }
          >
            Добавить выключенной
          </button>
        </div>
      </Show>
      <div class="pgrid">
        <For each={providerNames()}>
          {(n) => {
            const info = { name: n, balance: () => balances()[n], health: () => speech()[n] };
            return (
              <Show when={selectedProvider() === n} fallback={<ProviderCard {...info} />}>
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

function Stages(props: { name: string }): JSX.Element {
  return (
    <Show when={usedIn(props.name).length > 0} fallback={<span class="hint">нигде не используется</span>}>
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

function Balance(props: { name: string; balance: () => BalanceEntry | undefined; big?: boolean }): JSX.Element {
  const p = () => cfg.providers?.[props.name];
  return (
    <Show
      when={props.balance()}
      fallback={
        <Show when={kindOf(p()) === "openai" && !p()?.balance_check}>
          <span class="hint">баланс не проверяется</span>
        </Show>
      }
    >
      {(b) => (
        <>
          <div class={["money", { big: props.big }]}>
            <Show
              when={!b().error}
              fallback={
                <span class="bad" title={b().error}>
                  баланс не узнать
                </span>
              }
            >
              {money(b().balance)}
            </Show>
            <Show when={b().limits?.period_end}>
              {(end) => <span class="hint"> до {new Date(end()).toLocaleDateString("ru-RU")}</span>}
            </Show>
          </div>
          <Limits limits={b().limits} />
        </>
      )}
    </Show>
  );
}

function Health(props: { health: () => SpeechHealthEntry | undefined }): JSX.Element {
  return (
    <Show when={props.health()}>
      {(h) => (
        <span class={["state", { bad: !h().ok }]}>
          <span class={["dot", h().ok ? "ok" : "bad"]} />
          <span class="why">{h().ok ? h().detail || "на связи" : h().error}</span>
        </span>
      )}
    </Show>
  );
}

type ProviderInfoProps = {
  name: string;
  balance: () => BalanceEntry | undefined;
  health: () => SpeechHealthEntry | undefined;
};

function ProviderCard(props: ProviderInfoProps): JSX.Element {
  const p = () => cfg.providers?.[props.name];
  return (
    <a class="card pcard" href={href("providers", props.name)}>
      <div>
        <b class="pname">{props.name}</b>
        <div class="hint ell">
          {KINDS[kindOf(p())]}
          {address(p()) ? ` · ${address(p())}` : ""}
        </div>
      </div>
      <Balance name={props.name} balance={props.balance} />
      <Health health={props.health} />
      <Stages name={props.name} />
    </a>
  );
}

const DEFAULT_SOURCES: ReadonlyArray<string> = ["tavily", "model"];
const findSkill = (plugin: string, id: string) => all(cfg, "skills").find((s) => s.plugin === plugin && s.id === id);

type AliceUseState = string | { off: true; text: string } | null | undefined;
type AliceUseItem = {
  title: string;
  state: AliceUseState;
  where: ReadonlyArray<string>;
  place: string;
  none?: string;
  add?: boolean;
};

const aliceSearchState = (): AliceUseState => {
  const s = findSkill("search", "search");
  const k = (s?.settings?.backends ?? DEFAULT_SOURCES).indexOf("alice");
  if (k < 0) {
    return null;
  }
  if (s && !s.enabled) {
    return { off: true, text: "в источниках, но навык «Поиск в интернете» выключен" };
  }
  return k === 0 ? "ищет первой, остальные — если она не ответила" : `источник №${k + 1}: если предыдущие не ответили`;
};

const aliceAskState = (): AliceUseState => {
  const s = findSkill("search", "alice");
  if (s && !s.enabled) {
    return { off: true, text: "навык «Спросить Алису» выключен" };
  }
  if (!cfg.router) {
    return "маршрутизатора нет: инструмент ask_alice модель получает всегда";
  }
  const routes = routesWith("alice");
  if (routes.length === 0) {
    return null;
  }
  const ruled = (cfg.router.rules ?? []).some((r) => routes.includes(r.route));
  return `маршрут ${routes.map((r) => `«${routeTitle(r)}»`).join(", ")}${ruled ? "; «спроси у Алисы …» попадает туда правилом" : ""}`;
};

const addAliceRoute = (): void =>
  edit((c) => {
    addDefaultRoute(c, "alice");
    const r = c.router?.routes?.alice;
    if (r?.skills && !r.skills.includes("alice")) {
      r.skills.push("alice");
    }
  });

function aliceFirstOn(): string | null {
  const routes = Object.entries(cfg.router?.routes ?? {}).flatMap(([n, r]) => (r.alice_first ? [`«${routeTitle(n)}»`] : []));
  return routes.length > 0 ? routes.join(", ") : null;
}

/** The ways Alice can be used, each with its state and where it is switched. */
function AliceUses(props: { name: string; on: boolean }): JSX.Element {
  const at = (list: ReadonlyArray<{ provider: string }> | undefined): number => (list ?? []).findIndex((r) => r.provider === props.name);
  const chain = (list: ReadonlyArray<{ provider: string }> | undefined, first: string, spare: string): string | null => {
    const i = at(list);
    return i < 0 ? null : i === 0 ? first : spare;
  };
  const tts = () => cfg.tts?.[at(cfg.tts)];
  const uses = (): Array<AliceUseItem> => {
    const voice = tts();
    return [
      {
        title: "Слух",
        state: chain(cfg.stt, "распознаёт речь первой", "запасное распознавание"),
        where: ["path", "hear"],
        place: "Путь фразы → Слух",
      },
      {
        title: "Главная модель",
        state: chain(
          cfg.llm,
          "отвечает первой: модель-маршрутизатор пропускается, отказы уходят следующей модели",
          "запасная модель без инструментов",
        ),
        where: ["path", "model"],
        place: "Путь фразы → Модель",
      },
      {
        title: "Первая на маршрутах",
        state: aliceFirstOn(),
        where: ["path", "route"],
        place: "Путь фразы → Маршрут",
      },
      {
        title: "Голос",
        state: voice ? `голос «${voice.name}» в цепочке синтеза` : null,
        where: ["path", "voice"],
        place: "Путь фразы → Голос",
      },
      {
        title: "Источник поиска",
        state: aliceSearchState(),
        where: ["skills", "skill", "search", "search"],
        place: "Навыки → Поиск в интернете",
      },
      {
        title: "«Спросить Алису»",
        state: aliceAskState(),
        where: ["path", "route"],
        place: "Путь фразы → Маршрут",
        none: "ни в одном маршруте: модель не может спросить Алису",
        add: Boolean(cfg.router) && routesWith("alice").length === 0,
      },
    ];
  };
  return (
    <div class="f">
      <span>Где используется Алиса</span>
      <Show when={!props.on}>
        <p class="hint">Провайдер выключен: всё ниже пропускается, пока его не включить.</p>
      </Show>
      <ul class="uses">
        <For each={uses()}>
          {(u) => {
            const text = (): string => (typeof u.state === "string" ? u.state : (u.state?.text ?? u.none ?? "не используется"));
            const on = (): boolean => typeof u.state === "string";
            return (
              <li>
                <span class={["dot", on() && props.on ? "ok" : "off"]} />
                <div class="grow">
                  <b>{u.title}</b>
                  <div class="hint">{text()}</div>
                </div>
                <div class="where">
                  <Show when={u.add}>
                    <button type="button" class="small" onClick={addAliceRoute}>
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

function ProviderEditor(props: ProviderInfoProps): JSX.Element {
  const n = props.name;
  const p = () => cfg.providers?.[n];
  const openai = (): boolean => kindOf(p()) === "openai";
  const used = (): boolean => usedIn(n).length > 0;
  const set = setter((f) =>
    edit((s) => {
      const target = s.providers?.[n];
      if (target) {
        f(target);
      }
    }),
  );
  const [replacing, setReplacing] = createSignal(false);
  let keyBox: HTMLDivElement | undefined;
  const replace = (): void => {
    setReplacing(true);
    queueMicrotask(() => keyBox?.querySelector("input")?.focus());
  };
  const remove = async (): Promise<void> => {
    const yes = await ask({
      title: `Удалить провайдера «${n}»?`,
      text: "Файл ключа на колонке останется. Удаление вступит в силу после сохранения.",
      action: "Удалить",
    });
    if (!yes) {
      return;
    }
    setNewKeys((k) => {
      delete k[n];
    });
    edit((s) => {
      if (s.providers) {
        delete s.providers[n];
      }
    });
  };
  return (
    <section class="card pedit" aria-labelledby="prov-h">
      <div class="pside">
        <div class="bar">
          <div class="grow">
            <h2 id="prov-h">{n}</h2>
            <div class="hint">{KINDS[kindOf(p())]}</div>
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
          <AliceUses name={n} on={Boolean(p()?.enabled)} />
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
              onValue={(on) =>
                edit((s) => {
                  const target = s.providers?.[n];
                  if (target) {
                    put(target, "keep_warm", on ? undefined : false);
                  }
                })
              }
            />
          </Show>
          <CheckProvider name={n} config={() => snapshot(cfg)} />
        </div>
        <div class="bar end">
          <Show when={used()}>
            <span class="hint grow">Чтобы удалить, уберите его из Пути фразы.</span>
          </Show>
          <button type="button" class="ghost danger" disabled={used()} onClick={() => void remove()}>
            Удалить…
          </button>
        </div>
      </div>
    </section>
  );
}

function ProviderDialog(props: { onClose: () => void }): JSX.Element {
  const [name, setName] = createSignal("");
  const [key, setKey] = createSignal("");
  const [draft, setDraft] = createStore<ProviderConfig>(freshProvider("openai", ""));
  const [tried, setTried] = createSignal(false);
  const kind = (): ProviderKind => kindOf(draft);
  const set = setter(setDraft);
  const pickKind = (k: ProviderKind): void =>
    setDraft((d) => {
      for (const field of Object.keys(d)) {
        delete d[field];
      }
      Object.assign(d, freshProvider(k, name().trim()));
    });
  const nameError = (): string => {
    const n = name().trim();
    if (!n) {
      return "Нужно имя.";
    }
    if (!/^[A-Za-z0-9_.-]+$/.test(n)) {
      return "Имя — латиница, цифры, точка, дефис и _: из него получается имя файла ключа.";
    }
    return cfg.providers?.[n] ? `Провайдер «${n}» уже есть.` : "";
  };
  const provider = (): ProviderConfig => {
    const p = structuredClone(snapshot(draft));
    if (kind() === "openai") {
      p.key_file = `keys/${name().trim()}`;
    }
    return p;
  };
  const add = (e: SubmitEvent): void => {
    e.preventDefault();
    setTried(true);
    if (nameError() || providerProblem(draft)) {
      return;
    }
    const n = name().trim();
    edit((s) => {
      s.providers ??= {};
      s.providers[n] = provider();
    });
    if (kind() === "openai" && key().trim()) {
      setNewKeys((k) => void put(k, n, key().trim()));
    }
    say({ text: `Провайдер «${n}» добавлен. Его можно выбрать в Пути фразы.` });
    props.onClose();
  };
  return (
    <Modal title="Новый провайдер" onClose={props.onClose}>
      <form class="mform" onSubmit={add}>
        <div class="grid">
          <Pick class="wide" label="Вид" options={KIND_KEYS} labels={KINDS} value={kind()} onValue={pickKind} />
          <p class="hint wide">{KIND_HINTS[kind()]}</p>
          <Text
            label="Имя"
            placeholder={kind() === "openai" ? "openrouter" : kind()}
            value={name()}
            error={tried() && nameError()}
            onValue={setName}
          />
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
