import { createSignal, For, Show } from "solid-js";
import { D, Ico, MoveButtons, move } from "./chains.jsx";
import { ask } from "./dialog.jsx";
import { Area, Check, Num, Pick, Text } from "./fields.jsx";
import { FILLER_CATEGORIES, FILLER_LABELS } from "./fillers.jsx";
import { all, routerDefaults } from "./model.js";
import { href } from "./nav.js";
import { aliceOn, cfg, edit, kindOf, put } from "./state.js";
import { ROUTE_TITLES } from "./talklog.js";

export { ROUTE_TITLES };
export const routeTitle = (n) => ROUTE_TITLES[n] ?? n;

// Providers whose decision endpoint stationd knows or that set one.
const decides = (p) => kindOf(p) === "openai" && (!!p?.decisions_path || /^https:\/\/(openrouter\.ai|api\.commandcode\.ai)\//.test(p?.base_url ?? ""));

const openaiProviders = () =>
  Object.entries(cfg.providers ?? {})
    .filter(([, p]) => kindOf(p) === "openai")
    .map(([n]) => n);
const toolNames = () => [...new Set(all(cfg, "tools").map((t) => t.name))];

/** Routes whose model is offered skill `id`. */
export const routesWith = (id) =>
  Object.entries(cfg.router?.routes ?? {})
    .filter(([, r]) => r.skills?.includes(id))
    .map(([n]) => n);

/** Adds route `name` and its rules as stationd ships them, keeping what is already there. */
export function addDefaultRoute(c, name) {
  const d = routerDefaults();
  c.router.routes ??= {};
  c.router.routes[name] ??= structuredClone(d.routes?.[name] ?? { description: name, skills: [] });
  c.router.rules ??= [];
  for (const rule of d.rules ?? []) {
    if (rule.route === name && !c.router.rules.some((x) => x.pattern === rule.pattern)) c.router.rules.push(structuredClone(rule));
  }
}

/** Writes `value` at `key` of the router part `pick` returns; empty removes it. */
const write = (pick, key) => (value) => edit((c) => put(pick(c.router), key, value));

export function Router() {
  const r = () => cfg.router;
  const enable = () =>
    edit((c) => {
      const d = structuredClone(routerDefaults());
      d.backends = (d.backends ?? []).filter((b) => decides(c.providers?.[b.provider]));
      c.router = d;
    });
  const remove = async () => {
    const yes = await ask({
      title: "Убрать маршрутизатор?",
      text: "Правила и маршруты удалятся; каждый запрос пойдёт в модель со всеми инструментами.",
      action: "Убрать",
    });
    if (yes) edit((c) => void delete c.router);
  };
  return (
    <Show
      when={r()}
      fallback={
        <section class="card">
          <div class="bar">
            <div class="grow">
              <h2>Маршрутизатор не настроен</h2>
              <p class="hint">каждый запрос идёт в модель со всеми инструментами</p>
            </div>
            <button class="primary" onClick={enable}>
              Включить
            </button>
          </div>
          <p class="hint">Правила срабатывают за 0 мс; выбор моделью добавляет ~250–400 мс, зато модель видит меньше инструментов.</p>
        </section>
      }
    >
      <section class="card">
        <div class="bar">
          <Check label={r().enabled ? "Маршрутизатор включён" : "Маршрутизатор выключен, настройки сохранены"} value={r().enabled} onValue={write((x) => x, "enabled")} />
          <span class="grow" />
          <button class="ghost danger" onClick={remove}>
            Убрать…
          </button>
        </div>
      </section>
      <Rules />
      <Routes />
      <Decide />
    </Show>
  );
}

function Rules() {
  const [open, setOpen] = createSignal(-1);
  const list = () => cfg.router.rules ?? [];
  const routes = () => Object.keys(cfg.router.routes ?? {});
  const add = () => {
    const n = list().length;
    edit((c) => void (c.router.rules ??= []).push({ pattern: "", route: routes()[0] ?? "chat" }));
    setOpen(n);
  };
  const shift = (i, by) => {
    edit((c) => move(c.router.rules, i, by));
    if (open() === i) setOpen(i + by);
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
            <For each={list()} fallback={<tr><td colspan="5" class="hint">Правил нет: всё решает модель.</td></tr>}>
              {(rule, i) => {
                const isOpen = () => open() === i();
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
                      <td class={{ hint: !rule.say }}>{rule.say ? `«${rule.say}»` : rule.tool ? "ответит инструмент" : "ответит модель"}</td>
                      <td class="end">
                        <button class="link" aria-expanded={String(isOpen())} onClick={() => setOpen(isOpen() ? -1 : i())}>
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
                              onValue={write((x) => x.rules[i()], "pattern")}
                            />
                            <Pick label="Маршрут" options={routes()} labels={ROUTE_TITLES} value={rule.route} onValue={write((x) => x.rules[i()], "route")} />
                            <Pick
                              label="Инструмент без модели"
                              empty="нет, спросить модель"
                              options={toolNames()}
                              value={rule.tool}
                              onValue={(v) =>
                                edit((c) => {
                                  const x = c.router.rules[i()];
                                  put(x, "tool", v);
                                  if (!v) delete x.say;
                                })
                              }
                            />
                            <Show when={rule.tool}>
                              <Text label="Ответ" placeholder="Выключила." value={rule.say} onValue={write((x) => x.rules[i()], "say")} />
                            </Show>
                          </div>
                          <p class="hint">
                            Фраза в нижнем регистре, «ё» → «е», без знаков в конце. Если инструмент вернул ошибку, ответит модель.
                          </p>
                          <div class="bar">
                            <MoveButtons i={i()} n={list().length} onMove={(by) => shift(i(), by)} />
                            <span class="grow" />
                            <button
                              class="ghost danger"
                              onClick={() => {
                                edit((c) => c.router.rules.splice(i(), 1));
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
        <button onClick={add}>+ Добавить</button>
      </footer>
    </section>
  );
}

function Routes() {
  const [open, setOpen] = createSignal("");
  const [name, setName] = createSignal("");
  const names = () => Object.keys(cfg.router.routes ?? {});
  const nameError = () => {
    const n = name().trim();
    if (!n) return "";
    if (!/^[a-z_]+$/.test(n)) return "Латинские строчные и _.";
    return names().includes(n) ? "Такой маршрут уже есть." : "";
  };
  const add = (e) => {
    e.preventDefault();
    const n = name().trim();
    if (!n || nameError()) return;
    edit((c) => {
      c.router.routes ??= {};
      c.router.routes[n] = { description: "", skills: [] };
    });
    setName("");
    setOpen(n);
  };
  const first = () => cfg.router.backends?.[0]?.model;
  return (
    <section class="card flush">
      <header>
        <h2>Маршруты</h2>
        <span class="hint">{first() ? `если правило не подошло, маршрут выбирает ${first()}` : "если правило не подошло, маршрут выбирает модель"}</span>
      </header>
      <For each={names()}>{(n) => <RouteRow name={n} open={open() === n} onToggle={() => setOpen(open() === n ? "" : n)} />}</For>
      <footer>
        <form class="bar add grow" onSubmit={add}>
          <Text label="Новый маршрут" placeholder="lights" value={name()} error={nameError()} onValue={setName} />
          <button disabled={!name().trim() || !!nameError()}>+ Добавить</button>
        </form>
      </footer>
    </section>
  );
}

function RouteRow(props) {
  const route = () => cfg.router.routes[props.name];
  const at = (x) => x.routes[props.name];
  const used = () => (cfg.router.rules ?? []).some((rule) => rule.route === props.name);
  const skills = () => all(cfg, "skills");
  const skillTitle = (id) => skills().find((s) => s.id === id)?.title ?? id;
  const toggleSkill = (id, on) =>
    edit((c) => {
      const r = at(c.router);
      const now = new Set(r.skills ?? []);
      if (on) now.add(id);
      else now.delete(id);
      r.skills = [...now];
    });
  const summary = () =>
    [
      !route().skills ? "все инструменты" : route().skills.length ? route().skills.map(skillTitle).join(", ") : "без инструментов",
      route().call && `сразу ${route().call}`,
      route().alice_first && "сначала Алиса",
      route().filler && `фраза «${FILLER_LABELS[route().filler] ?? route().filler}»`,
    ]
      .filter(Boolean)
      .join(" · ");
  return (
    <div class={["rrow", { open: props.open }]}>
      <div class="li">
        <b class="rname">{routeTitle(props.name)}</b>
        <span class="hint grow ell">{route().description || props.name}</span>
        <span class="rsum">{summary()}</span>
        <button type="button" class="icon-btn" aria-expanded={String(!!props.open)} aria-label={props.open ? "Свернуть" : `Изменить ${routeTitle(props.name)}`} onClick={props.onToggle}>
          <Ico d={props.open ? D.close : D.open} />
        </button>
      </div>
      <Show when={props.open}>
        <div class="qbody">
          <div class="grid">
            <Text class="wide" label="Описание для модели выбора" value={route().description} onValue={write(at, "description")} />
            <Pick label="Сразу вызвать" empty="нет" options={toolNames()} value={route().call} onValue={write(at, "call")} />
            <Pick label="Сразу сказать" empty="нет" options={FILLER_CATEGORIES} labels={FILLER_LABELS} value={route().filler} onValue={write(at, "filler")} />
          </div>
          <Show when={route().call}>
            <p class="hint">
              {route().call} получает слова пользователя как <code>query</code>, затем модель отвечает по результату без инструментов.
            </p>
          </Show>
          <Check
            label="Сначала спросить Алису"
            value={!!route().alice_first}
            onValue={(on) => edit((c) => put(at(c.router), "alice_first", on || undefined))}
          />
          <Show when={route().alice_first}>
            <p class={["hint", { bad: !aliceOn() }]}>
              <Show when={aliceOn()} fallback={<>Алиса выключена, маршрут идёт сразу к модели. <a href={href("providers")}>Включить</a></>}>
                Отказ, ошибка и действие, которого колонка не умеет, уходят модели с навыками этого маршрута.
              </Show>
            </p>
          </Show>
          <Check
            label="Все инструменты"
            value={!route().skills}
            onValue={(on) => edit((c) => (on ? delete at(c.router).skills : (at(c.router).skills = [])))}
          />
          <Show when={route().skills}>
            <div class="chips" role="group" aria-label="Навыки маршрута">
              <For each={skills()}>
                {(s) => <Check label={s.title ?? s.id} value={route().skills.includes(s.id)} onValue={(on) => toggleSkill(s.id, on)} />}
              </For>
            </div>
            <p class="hint">Если навыки сейчас ничего не предлагают, модель получит все инструменты.</p>
          </Show>
          <div class="bar">
            <code>{props.name}</code>
            <span class="grow" />
            <button
              class="ghost danger"
              disabled={props.name === "chat" || used()}
              title={used() ? "Сначала уберите правила с этим маршрутом" : ""}
              onClick={() => edit((c) => void delete c.router.routes[props.name])}
            >
              Удалить
            </button>
          </div>
        </div>
      </Show>
    </div>
  );
}

function Decide() {
  const list = () => cfg.router.backends ?? [];
  const defaults = routerDefaults;
  const question = () => ({
    state: "…",
    questions: {
      route: {
        type: "choice",
        instructions: cfg.router.instructions || defaults().instructions,
        criteria: Object.fromEntries(Object.entries(cfg.router.routes ?? {}).map(([n, r]) => [n, r.description])),
      },
    },
  });
  const add = () => edit((c) => void (c.router.backends ??= []).push({ provider: openaiProviders()[0] ?? "", model: "" }));
  return (
    <section class="card">
      <div>
        <h2>Выбор маршрута моделью</h2>
        <p class="hint">
          по очереди; не уверены или не успели — модель со всеми инструментами
        </p>
      </div>
      <For each={list()} fallback={<p class="hint">Моделей нет: маршрут выбирают только правила.</p>}>
        {(b, i) => (
          <div class="bar backend">
            <Pick label="Провайдер" options={openaiProviders()} value={b.provider} onValue={write((x) => x.backends[i()], "provider")} />
            <Text class="grow" label="Модель" placeholder="typesafe/jev" value={b.model} onValue={write((x) => x.backends[i()], "model")} />
            <MoveButtons i={i()} n={list().length} onMove={(by) => edit((c) => move(c.router.backends, i(), by))} />
            <button class="ghost danger" onClick={() => edit((c) => c.router.backends.splice(i(), 1))}>
              Убрать
            </button>
          </div>
        )}
      </For>
      <div class="bar">
        <button onClick={add}>+ Добавить модель</button>
      </div>
      <div class="grid">
        <Num label="Ждать, мс" placeholder="600" value={cfg.router.timeout_ms} onValue={write((x) => x, "timeout_ms")} />
        <Num label="Один маршрут от, 0–1" placeholder={String(defaults().min_confidence ?? 0.6)} value={cfg.router.min_confidence} onValue={write((x) => x, "min_confidence")} />
        <Num label="Несколько маршрутов от, 0–1" placeholder={String(defaults().blend_confidence ?? 0.3)} value={cfg.router.blend_confidence} onValue={write((x) => x, "blend_confidence")} />
        <Num label="Сколько маршрутов" placeholder={String(defaults().blend_routes ?? 2)} value={cfg.router.blend_routes} onValue={write((x) => x, "blend_routes")} />
      </div>
      <p class="hint">
        Уверенность модели не ниже первого порога — один маршрут. Ниже, но не ниже второго — инструменты нескольких самых вероятных маршрутов вместе. Ещё ниже — модель со всеми инструментами.
      </p>
      <Area label="Инструкция модели" rows={2} placeholder={defaults().instructions} value={cfg.router.instructions} onValue={write((x) => x, "instructions")} />
      <details>
        <summary>Что видит модель</summary>
        <p class="hint">Инструкция и описания маршрутов; вместо state — распознанная фраза.</p>
        <pre class="mono">{JSON.stringify(question(), null, 2)}</pre>
      </details>
      <p class="hint">
        OpenRouter и CommandCode отвечают через Decisions API; другому провайдеру задайте путь решений в <a href="#providers">Провайдерах</a>.
      </p>
    </section>
  );
}
