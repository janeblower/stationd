import type { JSX } from "@solidjs/web";
import { createSignal, For, Show } from "solid-js";
import { D, Ico, MoveButtons, move } from "./chains.tsx";
import { ask } from "./dialog.tsx";
import { Area, Check, Num, Pick, Text } from "./fields.tsx";
import { FILLER_CATEGORIES, FILLER_LABELS } from "./fillers.tsx";
import { all, routerDefaults } from "./model.ts";
import { href } from "./nav.ts";
import { aliceOn, cfg, edit, kindOf, put } from "./state.ts";
import { ROUTE_TITLES } from "./talklog.ts";
import type { ProviderConfig, RouterConfig, StationConfig } from "./types.ts";

export { ROUTE_TITLES };
export const routeTitle = (n: string): string => ROUTE_TITLES[n] ?? n;

// Providers whose decision endpoint stationd knows or that set one.
const decides = (p: ProviderConfig | undefined): boolean =>
  kindOf(p) === "openai" && (Boolean(p?.decisions_path) || /^https:\/\/(openrouter\.ai|api\.commandcode\.ai)\//.test(p?.base_url ?? ""));

const openaiProviders = (): Array<string> => Object.entries(cfg.providers ?? {}).flatMap(([n, p]) => (kindOf(p) === "openai" ? [n] : []));
const toolNames = (): Array<string> => [...new Set(all(cfg, "tools").map((t) => t.name))];

/** Routes whose model is offered skill `id`. */
export const routesWith = (id: string): Array<string> =>
  Object.entries(cfg.router?.routes ?? {}).flatMap(([n, r]) => (r.skills?.includes(id) ? [n] : []));

/** Adds route `name` and its rules as stationd ships them, keeping what is already there. */
export function addDefaultRoute(c: StationConfig, name: string): void {
  if (!c.router) {
    return;
  }
  const d = routerDefaults();
  c.router.routes ??= {};
  c.router.routes[name] ??= structuredClone(d.routes?.[name] ?? { description: name, skills: [] });
  c.router.rules ??= [];
  for (const rule of d.rules ?? []) {
    if (rule.route === name && !c.router.rules.some((x) => x.pattern === rule.pattern)) {
      c.router.rules.push(structuredClone(rule));
    }
  }
}

/** Writes `value` at `key` of the router part `pick` returns; empty removes it. */
function write<T extends Record<string, unknown>, K extends keyof T & string>(
  pick: (router: RouterConfig) => T | undefined,
  key: K,
): (value: T[K] | "" | undefined) => void {
  return (value) =>
    edit((c) => {
      if (!c.router) {
        return;
      }
      const target = pick(c.router);
      if (target) {
        put(target, key, value);
      }
    });
}

const currentRouter = (): RouterConfig | undefined => cfg.router;
const enableRouter = (): void =>
  edit((c) => {
    const d = structuredClone(routerDefaults());
    d.backends = (d.backends ?? []).filter((b) => decides(c.providers?.[b.provider]));
    c.router = d;
  });
const removeRouter = async (): Promise<void> => {
  const yes = await ask({
    title: "Убрать маршрутизатор?",
    text: "Правила и маршруты удалятся; каждый запрос пойдёт в модель со всеми инструментами.",
    action: "Убрать",
  });
  if (yes) {
    edit((c) => {
      delete c.router;
    });
  }
};

export function Router(): JSX.Element {
  return (
    <Show
      when={currentRouter()}
      fallback={
        <section class="card">
          <div class="bar">
            <div class="grow">
              <h2>Маршрутизатор не настроен</h2>
              <p class="hint">каждый запрос идёт в модель со всеми инструментами</p>
            </div>
            <button type="button" class="primary" onClick={enableRouter}>
              Включить
            </button>
          </div>
          <p class="hint">Правила срабатывают за 0 мс; выбор моделью добавляет ~250–400 мс, зато модель видит меньше инструментов.</p>
        </section>
      }
    >
      {(router) => (
        <>
          <section class="card">
            <div class="bar">
              <Check
                label={router().enabled ? "Маршрутизатор включён" : "Маршрутизатор выключен, настройки сохранены"}
                value={router().enabled}
                onValue={write((x) => x, "enabled")}
              />
              <span class="grow" />
              <button type="button" class="ghost danger" onClick={() => void removeRouter()}>
                Убрать…
              </button>
            </div>
          </section>
          <Rules />
          <Routes />
          <Decide />
        </>
      )}
    </Show>
  );
}

const routerRules = () => cfg.router?.rules ?? [];
const routerRouteNames = (): Array<string> => Object.keys(cfg.router?.routes ?? {});

function Rules(): JSX.Element {
  const [open, setOpen] = createSignal(-1);
  const add = (): void => {
    const n = routerRules().length;
    edit((c) => {
      if (!c.router) {
        return;
      }
      c.router.rules ??= [];
      c.router.rules.push({ pattern: "", route: routerRouteNames()[0] ?? "chat" });
    });
    setOpen(n);
  };
  const shift = (i: number, by: number): void => {
    edit((c) => {
      if (c.router?.rules) {
        move(c.router.rules, i, by);
      }
    });
    if (open() === i) {
      setOpen(i + by);
    }
  };
  return (
    <section class="card flush">
      <header>
        <h2>Правила</h2>
        <span class="hint">сверху вниз, до первого совпадения</span>
      </header>
      <div class="scroll">
        <table class="t rules">
          <thead>
            <tr>
              <th scope="col">№</th>
              <th scope="col">Если фраза</th>
              <th scope="col">Что сделать</th>
              <th scope="col">Ответ</th>
              <th scope="col">
                <span class="sr">Действия</span>
              </th>
            </tr>
          </thead>
          <tbody>
            <For
              each={routerRules()}
              fallback={
                <tr>
                  <td colspan="5" class="hint">
                    Правил нет: всё решает модель.
                  </td>
                </tr>
              }
            >
              {(rule, i) => {
                const isOpen = (): boolean => open() === i();
                return (
                  <>
                    <tr class={{ sel: isOpen() }}>
                      <td class="hint">{i() + 1}</td>
                      <td>
                        <Show when={rule.pattern} fallback={<span class="bad">пусто</span>}>
                          <code>{rule.pattern}</code>
                        </Show>
                      </td>
                      <td>{rule.tool ?? `маршрут «${routeTitle(rule.route)}»`}</td>
                      <td class={{ hint: !rule.say }}>
                        {rule.say ? `«${rule.say}»` : rule.tool ? "ответит инструмент" : "ответит модель"}
                      </td>
                      <td class="end">
                        <button
                          type="button"
                          class="link"
                          aria-expanded={isOpen() ? "true" : "false"}
                          onClick={() => setOpen(isOpen() ? -1 : i())}
                        >
                          {isOpen() ? "Свернуть" : "Изменить"}
                        </button>
                      </td>
                    </tr>
                    <Show when={isOpen()}>
                      <tr class="edit">
                        <td colspan="5">
                          <div class="grid">
                            <Text
                              class="wide"
                              label="Выражение"
                              placeholder="^включи свет"
                              value={rule.pattern}
                              onValue={write((x) => x.rules?.[i()], "pattern")}
                            />
                            <Pick
                              label="Маршрут"
                              options={routerRouteNames()}
                              labels={ROUTE_TITLES}
                              value={rule.route}
                              onValue={write((x) => x.rules?.[i()], "route")}
                            />
                            <Pick
                              label="Инструмент без модели"
                              empty="нет, спросить модель"
                              options={toolNames()}
                              value={rule.tool}
                              onValue={(v) =>
                                edit((c) => {
                                  const x = c.router?.rules?.[i()];
                                  if (!x) {
                                    return;
                                  }
                                  put(x, "tool", v);
                                  if (!v) {
                                    delete x.say;
                                  }
                                })
                              }
                            />
                            <Show when={rule.tool}>
                              <Text label="Ответ" placeholder="Выключила." value={rule.say} onValue={write((x) => x.rules?.[i()], "say")} />
                            </Show>
                          </div>
                          <p class="hint">
                            Фраза в нижнем регистре, «ё» → «е», без знаков в конце. Если инструмент вернул ошибку, ответит модель.
                          </p>
                          <div class="bar">
                            <MoveButtons i={i()} n={routerRules().length} onMove={(by) => shift(i(), by)} />
                            <span class="grow" />
                            <button
                              type="button"
                              class="ghost danger"
                              onClick={() => {
                                edit((c) => {
                                  c.router?.rules?.splice(i(), 1);
                                });
                                setOpen(-1);
                              }}
                            >
                              Удалить
                            </button>
                          </div>
                        </td>
                      </tr>
                    </Show>
                  </>
                );
              }}
            </For>
          </tbody>
        </table>
      </div>
      <footer>
        <button type="button" onClick={add}>
          + Добавить
        </button>
      </footer>
    </section>
  );
}

const firstRouterModel = (): string | undefined => cfg.router?.backends?.[0]?.model;

function Routes(): JSX.Element {
  const [open, setOpen] = createSignal("");
  const [name, setName] = createSignal("");
  const nameError = (): string => {
    const n = name().trim();
    if (!n) {
      return "";
    }
    if (!/^[a-z_]+$/.test(n)) {
      return "Латинские строчные и _.";
    }
    return routerRouteNames().includes(n) ? "Такой маршрут уже есть." : "";
  };
  const add = (e: SubmitEvent): void => {
    e.preventDefault();
    const n = name().trim();
    if (!n || nameError()) {
      return;
    }
    edit((c) => {
      if (!c.router) {
        return;
      }
      c.router.routes ??= {};
      c.router.routes[n] = { description: "", skills: [] };
    });
    setName("");
    setOpen(n);
  };
  return (
    <section class="card flush">
      <header>
        <h2>Маршруты</h2>
        <span class="hint">
          {firstRouterModel()
            ? `если правило не подошло, маршрут выбирает ${firstRouterModel()}`
            : "если правило не подошло, маршрут выбирает модель"}
        </span>
      </header>
      <For each={routerRouteNames()}>
        {(n) => <RouteRow name={n} open={open() === n} onToggle={() => setOpen(open() === n ? "" : n)} />}
      </For>
      <footer>
        <form class="bar add grow" onSubmit={add}>
          <Text label="Новый маршрут" placeholder="lights" value={name()} error={nameError()} onValue={setName} />
          <button type="submit" disabled={!name().trim() || Boolean(nameError())}>
            + Добавить
          </button>
        </form>
      </footer>
    </section>
  );
}

const allSkills = () => all(cfg, "skills");
const skillTitle = (id: string): string => allSkills().find((s) => s.id === id)?.title ?? id;
const FILLER_LABEL_MAP: ReadonlyMap<string, string> = new Map(Object.entries(FILLER_LABELS));
const fillerLabel = (key: string): string => FILLER_LABEL_MAP.get(key) ?? key;

function RouteRow(props: { name: string; open: boolean; onToggle: () => void }): JSX.Element {
  const route = () => cfg.router?.routes?.[props.name];
  const at = (x: RouterConfig) => x.routes?.[props.name];
  const used = (): boolean => (cfg.router?.rules ?? []).some((rule) => rule.route === props.name);
  const toggleSkill = (id: string, on: boolean): void =>
    edit((c) => {
      if (!c.router) {
        return;
      }
      const r = at(c.router);
      if (!r) {
        return;
      }
      const now = new Set(r.skills ?? []);
      if (on) {
        now.add(id);
      } else {
        now.delete(id);
      }
      r.skills = [...now];
    });
  const summary = (): string => {
    const r = route();
    if (!r) {
      return "";
    }
    return [
      !r.skills ? "все инструменты" : r.skills.length > 0 ? r.skills.map(skillTitle).join(", ") : "без инструментов",
      r.call ? `сразу ${r.call}` : false,
      r.alice_first ? "сначала Алиса" : false,
      r.filler ? `фраза «${fillerLabel(r.filler)}»` : false,
    ]
      .filter(Boolean)
      .join(" · ");
  };
  return (
    <Show when={route()}>
      {(r) => (
        <div class={["rrow", { open: props.open }]}>
          <div class="li">
            <b class="rname">{routeTitle(props.name)}</b>
            <span class="hint grow ell">{r().description || props.name}</span>
            <span class="rsum">{summary()}</span>
            <button
              type="button"
              class="icon-btn"
              aria-expanded={props.open ? "true" : "false"}
              aria-label={props.open ? "Свернуть" : `Изменить ${routeTitle(props.name)}`}
              onClick={props.onToggle}
            >
              <Ico d={props.open ? D.close : D.open} />
            </button>
          </div>
          <Show when={props.open}>
            <div class="qbody">
              <div class="grid">
                <Text class="wide" label="Описание для модели выбора" value={r().description} onValue={write(at, "description")} />
                <Pick label="Сразу вызвать" empty="нет" options={toolNames()} value={r().call} onValue={write(at, "call")} />
                <Pick
                  label="Сразу сказать"
                  empty="нет"
                  options={FILLER_CATEGORIES}
                  labels={FILLER_LABELS}
                  value={r().filler}
                  onValue={write(at, "filler")}
                />
              </div>
              <Show when={r().call}>
                <p class="hint">
                  {r().call} получает слова пользователя как <code>query</code>, затем модель отвечает по результату без инструментов.
                </p>
              </Show>
              <Check
                label="Сначала спросить Алису"
                value={Boolean(r().alice_first)}
                onValue={(on) => write(at, "alice_first")(on || undefined)}
              />
              <Show when={r().alice_first}>
                <p class={["hint", { bad: !aliceOn() }]}>
                  <Show
                    when={aliceOn()}
                    fallback={
                      <>
                        Алиса выключена, маршрут идёт сразу к модели. <a href={href("providers")}>Включить</a>
                      </>
                    }
                  >
                    Отказ, ошибка и действие, которого колонка не умеет, уходят модели с навыками этого маршрута.
                  </Show>
                </p>
              </Show>
              <Check
                label="Все инструменты"
                value={!r().skills}
                onValue={(on) =>
                  edit((c) => {
                    if (!c.router) {
                      return;
                    }
                    const target = at(c.router);
                    if (!target) {
                      return;
                    }
                    if (on) {
                      delete target.skills;
                    } else {
                      target.skills = [];
                    }
                  })
                }
              />
              <Show when={r().skills}>
                {(selectedSkills) => (
                  <>
                    <div class="chips" role="group" aria-label="Навыки маршрута">
                      <For each={allSkills()}>
                        {(s) => (
                          <Check label={s.title || s.id} value={selectedSkills().includes(s.id)} onValue={(on) => toggleSkill(s.id, on)} />
                        )}
                      </For>
                    </div>
                    <p class="hint">Если навыки сейчас ничего не предлагают, модель получит все инструменты.</p>
                  </>
                )}
              </Show>
              <div class="bar">
                <code>{props.name}</code>
                <span class="grow" />
                <button
                  type="button"
                  class="ghost danger"
                  disabled={props.name === "chat" || used()}
                  title={used() ? "Сначала уберите правила с этим маршрутом" : ""}
                  onClick={() =>
                    edit((c) => {
                      if (c.router?.routes) {
                        delete c.router.routes[props.name];
                      }
                    })
                  }
                >
                  Удалить
                </button>
              </div>
            </div>
          </Show>
        </div>
      )}
    </Show>
  );
}

const routerBackends = () => cfg.router?.backends ?? [];
const addRouterBackend = (): void =>
  edit((c) => {
    if (!c.router) {
      return;
    }
    c.router.backends ??= [];
    c.router.backends.push({ provider: openaiProviders()[0] ?? "", model: "" });
  });

function Decide(): JSX.Element {
  const defaults = routerDefaults;
  const question = () => ({
    state: "…",
    questions: {
      route: {
        type: "choice",
        instructions: cfg.router?.instructions || defaults().instructions,
        criteria: Object.fromEntries(Object.entries(cfg.router?.routes ?? {}).map(([n, r]) => [n, r.description])),
      },
    },
  });
  return (
    <section class="card">
      <div>
        <h2>Выбор маршрута моделью</h2>
        <p class="hint">по очереди; не уверены или не успели — модель со всеми инструментами</p>
      </div>
      <For each={routerBackends()} fallback={<p class="hint">Моделей нет: маршрут выбирают только правила.</p>}>
        {(b, i) => (
          <div class="bar backend">
            <Pick label="Провайдер" options={openaiProviders()} value={b.provider} onValue={write((x) => x.backends?.[i()], "provider")} />
            <Text
              class="grow"
              label="Модель"
              placeholder="typesafe/jev"
              value={b.model}
              onValue={write((x) => x.backends?.[i()], "model")}
            />
            <MoveButtons
              i={i()}
              n={routerBackends().length}
              onMove={(by) =>
                edit((c) => {
                  if (c.router?.backends) {
                    move(c.router.backends, i(), by);
                  }
                })
              }
            />
            <button
              type="button"
              class="ghost danger"
              onClick={() =>
                edit((c) => {
                  c.router?.backends?.splice(i(), 1);
                })
              }
            >
              Убрать
            </button>
          </div>
        )}
      </For>
      <div class="bar">
        <button type="button" onClick={addRouterBackend}>
          + Добавить модель
        </button>
      </div>
      <div class="grid">
        <Num label="Ждать, мс" placeholder="600" value={cfg.router?.timeout_ms} onValue={write((x) => x, "timeout_ms")} />
        <Num
          label="Один маршрут от, 0–1"
          placeholder={String(defaults().min_confidence ?? 0.6)}
          value={cfg.router?.min_confidence}
          onValue={write((x) => x, "min_confidence")}
        />
        <Num
          label="Несколько маршрутов от, 0–1"
          placeholder={String(defaults().blend_confidence ?? 0.3)}
          value={cfg.router?.blend_confidence}
          onValue={write((x) => x, "blend_confidence")}
        />
        <Num
          label="Сколько маршрутов"
          placeholder={String(defaults().blend_routes ?? 2)}
          value={cfg.router?.blend_routes}
          onValue={write((x) => x, "blend_routes")}
        />
      </div>
      <p class="hint">
        Уверенность модели не ниже первого порога — один маршрут. Ниже, но не ниже второго — инструменты нескольких самых вероятных
        маршрутов вместе. Ещё ниже — модель со всеми инструментами.
      </p>
      <Area
        label="Инструкция модели"
        rows={2}
        placeholder={defaults().instructions}
        value={cfg.router?.instructions}
        onValue={write((x) => x, "instructions")}
      />
      <details>
        <summary>Что видит модель</summary>
        <p class="hint">Инструкция и описания маршрутов; вместо state — распознанная фраза.</p>
        <pre class="mono">{JSON.stringify(question(), null, 2)}</pre>
      </details>
      <p class="hint">
        OpenRouter и CommandCode отвечают через Decisions API; другому провайдеру задайте путь решений в{" "}
        <a href="#providers">Провайдерах</a>.
      </p>
    </section>
  );
}
