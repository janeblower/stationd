import { createSignal, For, Show } from "solid-js";
import { ask } from "./dialog.jsx";
import { Check, Num, Pick, Text } from "./fields.jsx";
import { FILLER_CATEGORIES, FILLER_LABELS } from "./fillers.jsx";
import { all, routerDefaults } from "./model.js";
import { cfg, edit, kindOf, put } from "./state.js";

const ROUTE_TITLES = { home: "Умный дом", music: "Музыка", search: "Поиск", device: "Колонка", weather: "Погода", chat: "Разговор" };

// Providers whose decision endpoint stationd knows or that set one.
const decides = (p) => kindOf(p) === "openai" && (!!p?.decisions_path || /^https:\/\/(openrouter\.ai|api\.commandcode\.ai)\//.test(p?.base_url ?? ""));

const openaiProviders = () =>
  Object.entries(cfg.providers ?? {})
    .filter(([, p]) => kindOf(p) === "openai")
    .map(([n]) => n);

/** Writes `value` at `key` of the router part `pick` returns; empty removes it. */
const write = (pick, key) => (value) => edit((c) => put(pick(c.router), key, value));

function move(list, i, by) {
  const j = i + by;
  if (j < 0 || j >= list.length) return;
  [list[i], list[j]] = [list[j], list[i]];
}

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
      text: "Маршруты и правила удалятся из конфига; каждый запрос снова пойдёт в модель со всеми инструментами.",
      action: "Убрать",
    });
    if (yes) edit((c) => void delete c.router);
  };
  return (
    <section>
      <p class="hint">
        Маршрутизатор решает до модели, куда отправить запрос. Сначала правила (регулярные выражения, 0 мс), затем
        модели выбора маршрута по очереди. Маршрут сужает инструменты модели, может сам вызвать инструмент, а правило
        с инструментом отвечает вовсе без модели. Если модели не уверены, не ответили или не успели — обычный путь:
        модель со всеми инструментами.
      </p>
      <Show
        when={r()}
        fallback={
          <div class="card">
            <b>Маршрутизатор выключен</b>
            <p class="hint">
              Модель выбора добавляет к каждому запросу без правила ~250–400 мс, зато модель получает меньше инструментов,
              а поиск начинается сразу.
            </p>
            <div class="bar">
              <button class="primary" onClick={enable}>
                Включить с настройками по умолчанию
              </button>
            </div>
          </div>
        }
      >
        <div class="card">
          <div class="bar">
            <Check label={r().enabled ? "Включён" : "Выключен, настройки сохранены"} value={r().enabled} onValue={write((x) => x, "enabled")} />
            <span class="grow" />
            <button class="ghost danger" onClick={remove}>
              Убрать…
            </button>
          </div>
          <div class="grid">
            <Num label="Ждать решения, мс" placeholder="600" value={r().timeout_ms} onValue={write((x) => x, "timeout_ms")} />
            <Num label="Минимальная уверенность, 0–1" placeholder="0.6" value={r().min_confidence} onValue={write((x) => x, "min_confidence")} />
          </div>
        </div>
        <Backends />
        <Routes />
        <Rules />
      </Show>
    </section>
  );
}

function Backends() {
  const list = () => cfg.router.backends ?? [];
  const add = () =>
    edit((c) => {
      c.router.backends ??= [];
      c.router.backends.push({ provider: openaiProviders()[0] ?? "", model: "" });
    });
  return (
    <>
      <h3>Модели выбора маршрута</h3>
      <p class="hint">
        Спрашиваются по очереди, пока одна не ответит. OpenRouter и CommandCode отвечают через свой Decisions API;
        для другого провайдера задайте путь решений на странице <a href="#providers">Провайдеры</a>.
      </p>
      <For each={list()}>
        {(b, i) => (
          <div class="card">
            <div class="bar">
              <Pick label="Провайдер" options={openaiProviders()} value={b.provider} onValue={write((x) => x.backends[i()], "provider")} />
              <Text class="grow" label="Модель" placeholder="typesafe/jev" value={b.model} onValue={write((x) => x.backends[i()], "model")} />
              <button class="small" aria-label="Выше" title="Выше" disabled={i() === 0} onClick={() => edit((c) => move(c.router.backends, i(), -1))}>
                ↑
              </button>
              <button class="small" aria-label="Ниже" title="Ниже" disabled={i() === list().length - 1} onClick={() => edit((c) => move(c.router.backends, i(), 1))}>
                ↓
              </button>
              <button class="x" aria-label="Убрать" title="Убрать" onClick={() => edit((c) => c.router.backends.splice(i(), 1))}>
                ×
              </button>
            </div>
          </div>
        )}
      </For>
      <button class="add" onClick={add}>
        + Добавить модель
      </button>
    </>
  );
}

function Routes() {
  const [name, setName] = createSignal("");
  const names = () => Object.keys(cfg.router.routes ?? {});
  const nameError = () => {
    const n = name().trim();
    if (!n) return "";
    if (!/^[a-z_]+$/.test(n)) return "Имя — латинские строчные буквы и _.";
    return names().includes(n) ? "Такой маршрут уже есть." : "";
  };
  const add = () => {
    const n = name().trim();
    if (!n || nameError()) return;
    edit((c) => {
      c.router.routes ??= {};
      c.router.routes[n] = { description: "", skills: [] };
    });
    setName("");
  };
  return (
    <>
      <h3>Маршруты</h3>
      <p class="hint">
        Описание маршрута получает модель выбора. Навыки задают, какие инструменты увидит основная модель; без выбора —
        все. Если навыки маршрута сейчас ничего не предлагают, модель тоже получает все инструменты.
      </p>
      <For each={names()}>{(n) => <RouteCard name={n} />}</For>
      <div class="bar add">
        <Text label="Новый маршрут" placeholder="lights" value={name()} error={nameError()} onValue={setName} />
        <button onClick={add} disabled={!name().trim() || !!nameError()}>
          Добавить маршрут
        </button>
      </div>
    </>
  );
}

function RouteCard(props) {
  const route = () => cfg.router.routes[props.name];
  const at = (x) => x.routes[props.name];
  const used = () => (cfg.router.rules ?? []).some((rule) => rule.route === props.name);
  const skills = () => all(cfg, "skills");
  const tools = () => [...new Set(all(cfg, "tools").map((t) => t.name))];
  const toggleSkill = (id, on) =>
    edit((c) => {
      const r = at(c.router);
      const now = new Set(r.skills ?? []);
      if (on) now.add(id);
      else now.delete(id);
      r.skills = [...now];
    });
  return (
    <div class="card">
      <div class="bar">
        <b>{ROUTE_TITLES[props.name] ?? props.name}</b>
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
      <div class="grid">
        <Text class="wide" label="Описание для модели выбора" value={route().description} onValue={write(at, "description")} />
        <Pick label="Сразу вызвать инструмент" empty="нет" options={tools()} value={route().call} onValue={write(at, "call")} />
        <Pick
          label="Сразу сказать фразу"
          empty="нет"
          options={FILLER_CATEGORIES}
          labels={FILLER_LABELS}
          value={route().filler}
          onValue={write(at, "filler")}
        />
      </div>
      <Check
        label="Все инструменты"
        value={!route().skills}
        onValue={(on) => edit((c) => (on ? delete at(c.router).skills : (at(c.router).skills = [])))}
      />
      <Show when={route().skills}>
        <div class="chips">
          <For each={skills()}>
            {(s) => <Check label={s.title ?? s.id} value={route().skills.includes(s.id)} onValue={(on) => toggleSkill(s.id, on)} />}
          </For>
        </div>
      </Show>
      <Show when={route().call}>
        <p class="hint">
          {route().call} вызывается со словами пользователя как <code>query</code>, затем модель отвечает по результату без
          инструментов.
        </p>
      </Show>
    </div>
  );
}

function Rules() {
  const list = () => cfg.router.rules ?? [];
  const routes = () => Object.keys(cfg.router.routes ?? {});
  const tools = () => [...new Set(all(cfg, "tools").map((t) => t.name))];
  const add = () =>
    edit((c) => {
      c.router.rules ??= [];
      c.router.rules.push({ pattern: "", route: routes()[0] ?? "chat" });
    });
  return (
    <>
      <h3>Правила</h3>
      <p class="hint">
        Регулярные выражения по фразе в нижнем регистре, с «е» вместо «ё» и без знаков в конце; первое совпавшее решает.
        Правило с инструментом вызывает его без модели и говорит заданную фразу; если инструмент вернул ошибку, запрос
        обработает модель.
      </p>
      <For each={list()}>
        {(rule, i) => (
          <div class="card">
            <div class="grid">
              <Text class="wide" label={`Правило ${i() + 1}: выражение`} placeholder="^включи свет" value={rule.pattern} onValue={write((x) => x.rules[i()], "pattern")} />
              <Pick label="Маршрут" options={routes()} value={rule.route} onValue={write((x) => x.rules[i()], "route")} />
              <Pick
                label="Инструмент без модели"
                empty="нет — спросить модель"
                options={tools()}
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
            <div class="bar">
              <span class="grow" />
              <button class="small" aria-label="Выше" title="Выше" disabled={i() === 0} onClick={() => edit((c) => move(c.router.rules, i(), -1))}>
                ↑
              </button>
              <button class="small" aria-label="Ниже" title="Ниже" disabled={i() === list().length - 1} onClick={() => edit((c) => move(c.router.rules, i(), 1))}>
                ↓
              </button>
              <button class="ghost danger" onClick={() => edit((c) => c.router.rules.splice(i(), 1))}>
                Удалить
              </button>
            </div>
          </div>
        )}
      </For>
      <button class="add" onClick={add}>
        + Добавить правило
      </button>
    </>
  );
}
