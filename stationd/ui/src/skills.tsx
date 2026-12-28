import "./skills.css";
import type { JSX } from "@solidjs/web";
import { createSignal, For, Match, Show, Switch, onCleanup, onSettled, snapshot } from "solid-js";
import { apiJson, parseJson } from "./api.ts";
import { MoveButtons, move } from "./chains.tsx";
import { ConnectionDialog } from "./connections.tsx";
import { PluginDialog, SkillDialog, loadScripts } from "./create.tsx";
import { ask, say } from "./dialog.tsx";
import { Check, Lines, Num, Pairs, Pick, Text } from "./fields.tsx";
import { LOCAL_ABILITIES, SKILL_STATES, all, blockers, plugins, routerDefaults, skillState } from "./model.ts";
import { href, route } from "./nav.ts";
import { CopyPackageDialog, builtinExport, download } from "./packagecopy.tsx";
import { CodeArea, SkillAbout, SkillTools, cfgBind, toolState } from "./plugedit.tsx";
import { addDefaultRoute, routeTitle, routesWith } from "./router.tsx";
import { cfg, edit, getPath, providerNames, prune, savedConfig, setPath } from "./state.ts";
import { NotFound, Seg, ToolDialog, ToolList, ToolPage, hideBuiltin, plural } from "./tools.tsx";
import type { GuardFn, JsonValue, PluginCheckResponse, PluginSkillView, PluginView, StationConfig } from "./types.ts";

const skillPath = (s: PluginSkillView): string => `plugins.${s.plugin}.skills.${s.id}`;
const findSkill = (id: string, c: StationConfig = cfg): PluginSkillView | undefined => all(c, "skills").find((s) => s.id === id);

// A built-in skill is written only while it differs from its default, so
// switching it back leaves no trace in the config. A skill that is off by
// default keeps `enabled` written while it has settings: without it the
// settings alone would read as "on".
function toggle(s: PluginSkillView, on: boolean): void {
  edit((c) => {
    if (!s.builtin) {
      setPath(c, `${skillPath(s)}.enabled`, on);
      return;
    }
    const byDefault = !s.off_by_default;
    const settingsObj = getPath(c, `${skillPath(s)}.settings`);
    const hasSettings =
      typeof settingsObj === "object" && settingsObj !== null && !Array.isArray(settingsObj) && Object.keys(settingsObj).length > 0;
    setPath(c, `${skillPath(s)}.enabled`, on === byDefault && !hasSettings ? undefined : on);
    prune(c, skillPath(s));
  });
}

function setSetting(s: PluginSkillView, name: string, value: JsonValue | undefined): void {
  edit((c) => {
    setPath(c, `${skillPath(s)}.settings.${name}`, value);
    prune(c, `${skillPath(s)}.settings`);
    if (s.off_by_default) {
      const settingsObj = getPath(c, `${skillPath(s)}.settings`);
      const has =
        typeof settingsObj === "object" && settingsObj !== null && !Array.isArray(settingsObj) && Object.keys(settingsObj).length > 0;
      setPath(c, `${skillPath(s)}.enabled`, has || s.enabled !== !s.off_by_default ? s.enabled : undefined);
    }
    prune(c, skillPath(s));
  });
}

function setDomains(s: PluginSkillView, domains: Array<string> | undefined): void {
  edit((c) => {
    setPath(c, `${skillPath(s)}.ha_domains`, domains);
    prune(c, skillPath(s));
  });
}

/** Why an enabled skill's tools cannot all run, one line per cause. */
const skillProblems = (s: PluginSkillView): Array<string> => [
  ...new Set(
    s.tools.flatMap((n) => {
      const st = toolState(n);
      if (st.dot === "ok") {
        return [];
      }
      return [blockers(cfg, n).length > 0 ? st.text : `${n}: ${st.text}`];
    }),
  ),
];

const toOverview = (): void => {
  if (route().rest.length > 0) {
    location.hash = href("skills");
  }
};

type DialogRequest =
  | { kind: "connection"; plugin?: string }
  | { kind: "tool"; plugin?: string }
  | { kind: "skill"; plugin?: string }
  | { kind: "plugin" }
  | { kind: "copy"; id: string };

// The creation dialog open on this section: {kind, plugin?, id?}.
const [dialog, setDialog] = createSignal<DialogRequest | null>(null);
const routeRest = () => route().rest;
const closeDialog = (): void => {
  setDialog(null);
};

export function Skills(props: { guard: GuardFn; refresh: () => Promise<void> }): JSX.Element {
  onCleanup(() => setDialog(null));
  return (
    <>
      <Switch fallback={<SkillList guard={props.guard} refresh={props.refresh} />}>
        <Match when={routeRest()[0] === "tools"}>
          <ToolList guard={props.guard} refresh={props.refresh} />
        </Match>
        <Match when={routeRest()[0] === "skill" ? routeRest() : null} keyed>
          {(v) => <SkillPage plugin={v[1] ?? ""} id={v[2] ?? ""} />}
        </Match>
        <Match when={routeRest()[0] === "tool" ? routeRest() : null} keyed>
          {(v) => <ToolPage plugin={v[1] ?? ""} name={v[2] ?? ""} guard={props.guard} />}
        </Match>
      </Switch>
      <Show when={dialog()} keyed>
        {(d) => {
          switch (d.kind) {
            case "connection":
              return <ConnectionDialog plugin={d.plugin} guard={props.guard} onClose={closeDialog} />;
            case "tool":
              return <ToolDialog plugin={d.plugin} guard={props.guard} onClose={closeDialog} />;
            case "skill":
              return <SkillDialog plugin={d.plugin} guard={props.guard} onClose={closeDialog} />;
            case "plugin":
              return <PluginDialog guard={props.guard} onClose={closeDialog} />;
            case "copy":
              return <CopyPackageDialog id={d.id} guard={props.guard} onClose={closeDialog} />;
          }
        }}
      </Show>
    </>
  );
}

const userPackageIds = (): Array<string> => plugins(cfg).flatMap((p) => (p.builtin ? [] : [p.id]));

function SkillList(props: { guard: GuardFn; refresh: () => Promise<void> }): JSX.Element {
  const [preview, setPreview] = createSignal<PluginCheckResponse | null>(null);
  const [query, setQuery] = createSignal("");
  const fits = (s: PluginSkillView): boolean => {
    const q = query().trim().toLowerCase();
    return !q || [s.title, s.description, s.id, ...s.examples].some((x) => x.toLowerCase().includes(q));
  };
  const ids = (list: ReadonlyArray<PluginSkillView>): Array<string> => list.flatMap((s) => (fits(s) ? [s.id] : []));
  const builtinIds = (): Array<string> => ids(plugins(cfg).flatMap((p) => (p.builtin ? p.skills : [])));
  return (
    <section>
      <div class="head">
        <h1>Навыки</h1>
        <input
          type="search"
          placeholder="Поиск"
          aria-label="Поиск навыков"
          value={query()}
          onInput={(e) => setQuery(e.currentTarget.value)}
        />
        <button type="button" onClick={() => void props.refresh()}>
          Обновить
        </button>
        <AddMenu guard={props.guard} onPreview={setPreview} />
      </div>
      <Seg />
      <Show when={preview()}>{(p) => <ImportPreview p={p()} onClose={() => setPreview(null)} />}</Show>
      <Show when={!hideBuiltin()}>
        <div class="card flush">
          <header>
            <h2>Встроенные</h2>
          </header>
          <For each={builtinIds()} fallback={<p class="empty">Ничего не найдено.</p>}>
            {(id) => <SkillRow id={id} />}
          </For>
        </div>
      </Show>
      <For each={userPackageIds()}>{(id) => <UserPackage id={id} ids={ids} />}</For>
      <Show when={hideBuiltin() && userPackageIds().length === 0}>
        <p class="card hint">Своих навыков пока нет: «+ Добавить» → навык или пакет.</p>
      </Show>
      <Show when={!hideBuiltin()}>
        <LocalAbilities />
      </Show>
    </section>
  );
}

const isHaConfigured = (): boolean => Boolean(cfg.plugins?.home_assistant?.connections?.home_assistant);

/** «+ Добавить»: a new skill or package, or one brought in from a file or Home Assistant. */
function AddMenu(props: { guard: GuardFn; onPreview: (p: PluginCheckResponse) => void }): JSX.Element {
  let menu: HTMLDetailsElement | undefined;
  let input: HTMLInputElement | undefined;
  const run = (fn: () => void) => (): void => {
    if (menu) {
      menu.open = false;
    }
    fn();
  };
  const pick = (e: Event & { currentTarget: HTMLInputElement }): void => {
    const file = e.currentTarget.files?.[0];
    e.currentTarget.value = "";
    if (!file) {
      return;
    }
    void props.guard(async () => {
      let plugin: JsonValue;
      try {
        plugin = parseJson<JsonValue>(await file.text());
      } catch {
        throw new Error(`${file.name}: это не JSON`);
      }
      props.onPreview(await apiJson<PluginCheckResponse>("/api/plugins/check", { config: snapshot(cfg), plugin }));
    });
  };
  return (
    <>
      <input ref={input} type="file" accept=".json,application/json" hidden onChange={pick} />
      <details class="menu" ref={menu}>
        <summary class="primary">+ Добавить</summary>
        <div class="menu-list">
          <button type="button" onClick={run(() => setDialog({ kind: "skill" }))}>
            Навык
          </button>
          <button type="button" onClick={run(() => setDialog({ kind: "plugin" }))}>
            Пакет
          </button>
          <button type="button" onClick={run(() => input?.click())}>
            Пакет из файла…
          </button>
          <Show when={isHaConfigured()}>
            <button type="button" onClick={run(() => void props.guard(loadScripts))}>
              Скрипты Home Assistant
            </button>
          </Show>
        </div>
      </details>
    </>
  );
}

function UserPackage(props: { id: string; ids: (list: ReadonlyArray<PluginSkillView>) => Array<string> }): JSX.Element {
  const pkg = (): PluginView | undefined => plugins(cfg).find((x) => x.id === props.id);
  return (
    <Show when={pkg()}>
      {(p) => (
        <div class="card flush">
          <header class="pkg">
            <h2>
              {p().title}{" "}
              <span class="badge" title={`Id пакета: ${props.id}`}>
                свой пакет
              </span>
            </h2>
            <PackageActions p={p()} />
          </header>
          <Show when={p().description}>
            <p class="hint pkg-about">{p().description}</p>
          </Show>
          <For each={props.ids(p().skills)} fallback={<p class="empty">Навыков нет.</p>}>
            {(id) => <SkillRow id={id} />}
          </For>
        </div>
      )}
    </Show>
  );
}

function PackageActions(props: { p: PluginView }): JSX.Element {
  const id = (): string => props.p.id;
  const remove = async (): Promise<void> => {
    const yes = await ask({
      title: `Удалить пакет «${props.p.title}»?`,
      text: "Вместе с ним уйдут его подключения, инструменты и навыки. Удаление вступит в силу после сохранения.",
      action: "Удалить",
    });
    if (!yes) {
      return;
    }
    toOverview();
    edit((c) => {
      if (c.plugins) {
        delete c.plugins[id()];
      }
      prune(c, "plugins");
    });
  };
  return (
    <div class="bar">
      <Show
        when={!props.p.builtin}
        fallback={
          <>
            <button type="button" class="small" onClick={() => download(`${id()}.plugin.json`, builtinExport(id()))}>
              Экспорт
            </button>
            <button type="button" class="small" onClick={() => setDialog({ kind: "copy", id: id() })}>
              Создать копию…
            </button>
          </>
        }
      >
        <button type="button" class="small" onClick={() => setDialog({ kind: "skill", plugin: id() })}>
          + Навык
        </button>
        <button type="button" class="small" onClick={() => setDialog({ kind: "tool", plugin: id() })}>
          + Инструмент
        </button>
        <button type="button" class="small" onClick={() => setDialog({ kind: "connection", plugin: id() })}>
          + Подключение
        </button>
        <button
          type="button"
          class="small"
          onClick={() => download(`${id()}.plugin.json`, { id: id(), ...snapshot(cfg.plugins?.[id()] ?? {}) })}
        >
          Экспорт
        </button>
        <button type="button" class="small ghost danger" onClick={() => void remove()}>
          Удалить…
        </button>
      </Show>
    </div>
  );
}

function SkillRow(props: { id: string }): JSX.Element {
  return (
    <Show when={findSkill(props.id)}>
      {(s) => {
        const state = () => skillState(cfg, s());
        const changed = (): boolean => JSON.stringify(s()) !== JSON.stringify(findSkill(props.id, savedConfig()));
        const count = (): number => s().tools.length;
        return (
          <div class={["li", "skrow", { off: !s().enabled }]}>
            <label class="check">
              <input
                type="checkbox"
                role="switch"
                aria-label={s().title}
                checked={s().enabled}
                onChange={(e) => toggle(s(), e.currentTarget.checked)}
              />
            </label>
            <div class="grow">
              <a class="sname" href={href("skills", "skill", s().plugin, s().id)}>
                {s().title}
              </a>
              <Show
                when={state() === "broken" || state() === "degraded"}
                fallback={
                  <Show when={s().description}>
                    <div class="hint ell">{s().description}</div>
                  </Show>
                }
              >
                <div class="hint bad">
                  {SKILL_STATES[state()]} · {skillProblems(s()).join(" · ")}
                </div>
              </Show>
            </div>
            <Show when={changed()}>
              <span class="badge warn">изменено</span>
            </Show>
            <span class="hint count">
              {!s().enabled ? "выкл" : count() > 0 ? `${count()} ${plural(count(), "инструмент", "инструмента", "инструментов")}` : ""}
            </span>
          </div>
        );
      }}
    </Show>
  );
}

function LocalAbilities(): JSX.Element {
  return (
    <details class="local">
      <summary>Колонка сама умеет: {LOCAL_ABILITIES.map(([n]) => n.toLowerCase()).join(", ")}</summary>
      <dl class="facts">
        <For each={LOCAL_ABILITIES}>
          {([name, examples]) => (
            <div>
              <dt>{name}</dt>
              <dd>{examples}</dd>
            </div>
          )}
        </For>
      </dl>
      <p class="hint">Колонка выполняет их без stationd и без сети, здесь их не настроить.</p>
    </details>
  );
}

/** The router routes that offer skill `id` to the model. */
function SkillRoutes(props: { id: string }): JSX.Element {
  const routes = (): Array<string> => routesWith(props.id);
  // A route stationd ships with this skill that a config saved earlier lacks.
  const shipped = (): string | undefined =>
    Object.entries(routerDefaults().routes ?? {}).find(([n, r]) => r.skills?.includes(props.id) && !cfg.router?.routes?.[n])?.[0];
  return (
    <Show when={cfg.router}>
      <div class="f">
        <span>В маршрутах</span>
        <Show
          when={routes().length > 0}
          fallback={
            <>
              <p class="hint">
                Ни в одном: модель получит навык, только когда маршрут не выбран и ей отданы все инструменты. Добавить —{" "}
                <a href={href("path", "route")}>Путь фразы → Маршрут</a>.
              </p>
              <Show when={shipped()}>
                {(routeName) => (
                  <div>
                    <button type="button" class="small" onClick={() => edit((c) => addDefaultRoute(c, routeName()))}>
                      Добавить маршрут «{routeTitle(routeName())}» с его правилами
                    </button>
                  </div>
                )}
              </Show>
            </>
          }
        >
          <p class="about-text">
            {routes()
              .map((r) => `«${routeTitle(r)}»`)
              .join(", ")}{" "}
            · <a href={href("path", "route")}>изменить</a>
          </p>
        </Show>
      </div>
    </Show>
  );
}

function asString(v: JsonValue | undefined): string | undefined {
  return typeof v === "string" ? v : undefined;
}

function asStringArray(v: JsonValue | undefined): Array<string> | undefined {
  return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : undefined;
}

function SkillPage(props: { plugin: string; id: string }): JSX.Element {
  const skill = (): PluginSkillView | undefined => all(cfg, "skills").find((x) => x.plugin === props.plugin && x.id === props.id);
  const pkg = (): PluginView | undefined => plugins(cfg).find((x) => x.id === props.plugin);
  const bind = cfgBind(`plugins.${props.plugin}.skills.${props.id}`, (c) => c.plugins?.[props.plugin]?.skills?.[props.id]);
  onSettled(() => window.scrollTo(0, 0));
  const remove = async (title: string): Promise<void> => {
    const yes = await ask({
      title: `Удалить навык «${title}»?`,
      text: "Удаление вступит в силу после сохранения.",
      action: "Удалить",
    });
    if (!yes) {
      return;
    }
    toOverview();
    edit((c) => {
      const skills = c.plugins?.[props.plugin]?.skills;
      if (skills) {
        delete skills[props.id];
      }
      prune(c, `plugins.${props.plugin}.skills`);
    });
  };
  return (
    <section>
      <Show when={skill()} fallback={<NotFound text="Такого навыка нет." />}>
        {(s) => {
          const state = () => skillState(cfg, s());
          return (
            <>
              <div class="head">
                <div class="title">
                  <nav class="crumbs" aria-label="Навигация">
                    <a href={href("skills")}>Навыки</a> / {pkg()?.title}
                  </nav>
                  <h1>{s().title}</h1>
                </div>
                <Check label={s().enabled ? "Включён" : "Выключен"} value={s().enabled} onValue={(v) => toggle(s(), v)} />
                <Show when={!s().builtin}>
                  <button type="button" class="danger" onClick={() => void remove(s().title)}>
                    Удалить
                  </button>
                </Show>
              </div>
              <Show when={s().enabled && state() !== "ok" && skillProblems(s()).length > 0}>
                <p class="alert bad">
                  {SKILL_STATES[state()]} · {skillProblems(s()).join(" · ")} · <a href={href("connections")}>Подключения</a>
                </p>
              </Show>
              <div class="split">
                <div class="col">
                  <section class="card" aria-labelledby="skill-h">
                    <h2 id="skill-h">Навык</h2>
                    <Show when={!s().builtin} fallback={<BuiltinAbout s={s()} />}>
                      <Text label="Название" placeholder={props.id} value={asString(bind.v("title"))} onValue={bind.set("title")} />
                      <SkillAbout bind={bind} />
                    </Show>
                    <SkillRoutes id={s().id} />
                  </section>
                  <Show when={s().builtin && ((s().builtin_settings?.length ?? 0) > 0 || s().id === "devices")}>
                    <section class="card" aria-labelledby="set-h">
                      <h2 id="set-h">Настройки</h2>
                      <SkillSettings s={s()} />
                      <Show when={s().id === "devices"}>
                        <Lines
                          label="Домены Home Assistant"
                          rows={3}
                          value={asStringArray(getPath(cfg, `${skillPath(s())}.ha_domains`)) ?? s().ha_domains}
                          onValue={(v) => setDomains(s(), v)}
                        />
                      </Show>
                    </section>
                  </Show>
                  <Show when={pkg()}>
                    {(p) => (
                      <section class="card" aria-labelledby="pkg-h">
                        <h2 id="pkg-h">
                          Пакет «{p().title}» <span class="badge">{p().builtin ? "встроенный" : "свой"}</span>
                        </h2>
                        <Show when={p().description}>
                          <p class="hint">{p().description}</p>
                        </Show>
                        <PackageActions p={p()} />
                      </section>
                    )}
                  </Show>
                </div>
                <section class="card flush" aria-labelledby="gives-h">
                  <header>
                    <h2 id="gives-h">Даёт модели</h2>
                    <span class="hint">пока навык включён</span>
                  </header>
                  <SkillTools bind={bind} tools={s().builtin ? s().tools : undefined} readOnly={s().builtin} skill={s().id} />
                </section>
              </div>
            </>
          );
        }}
      </Show>
    </section>
  );
}

function BuiltinAbout(props: { s: PluginSkillView }): JSX.Element {
  const s = (): PluginSkillView => props.s;
  return (
    <>
      <Show when={s().description}>
        <p class="about-text">{s().description}</p>
      </Show>
      <Show when={s().examples.length > 0}>
        <div class="f">
          <span>Примеры фраз</span>
          <p class="about-text">
            {s()
              .examples.map((e) => `«${e}»`)
              .join(", ")}
          </p>
        </div>
      </Show>
      <div class="chips">
        <Show when={s().offline}>
          <span class="badge">работает без сети</span>
        </Show>
        <Show when={s().ha_domains.length > 0 && s().id !== "devices"}>
          <span class="badge">домены HA: {s().ha_domains.join(", ")}</span>
        </Show>
      </div>
      <p class="hint">Встроенный навык: меняются только настройки. Чтобы править остальное, создайте копию пакета.</p>
    </>
  );
}

// Settings of the built-in skills; empty fields keep stationd's defaults.
function SkillSettings(props: { s: PluginSkillView }): JSX.Element {
  const s = (): PluginSkillView => props.s;
  const set =
    (name: string) =>
    (value: JsonValue | undefined): void =>
      setSetting(s(), name, value);
  const has = (name: string): boolean => (s().builtin_settings ?? []).includes(name);
  return (
    <>
      <Show when={has("todo_entity")}>
        <Text label="Список по умолчанию" placeholder="todo.shopping_list" value={s().settings?.todo_entity} onValue={set("todo_entity")} />
      </Show>
      <Show when={has("sounds")}>
        <Pairs
          label="Свои звуки: название = ссылка (http/https; HLS или MP3 без ICY)"
          rows={3}
          value={s().settings?.sounds}
          onValue={set("sounds")}
        />
      </Show>
      <Show when={has("backends")}>
        <SearchSources value={s().settings?.backends} onValue={set("backends")} />
      </Show>
      <Show when={has("fallback_model")}>
        <h3>Модель с поиском</h3>
        <div class="grid">
          <Pick
            label="Провайдер"
            options={providerNames("llm")}
            value={s().settings?.fallback_provider ?? "openrouter"}
            onValue={set("fallback_provider")}
          />
          <Text
            label="Модель с поиском"
            placeholder="google/gemini-2.5-flash-lite:online"
            value={s().settings?.fallback_model}
            onValue={set("fallback_model")}
          />
        </div>
        <p class="hint">
          Источник «Модель с поиском» в списке выше. У OpenRouter — суффикс :online, около $0.015 за запрос. Пусто — модель по умолчанию;
          пробел — без запасного поиска.
        </p>
      </Show>
      <Show when={has("start")}>
        <div class="grid">
          <Text type="time" label="С" placeholder="23:00" value={s().settings?.start ?? "23:00"} onValue={set("start")} />
          <Text type="time" label="До" placeholder="07:00" value={s().settings?.end ?? "07:00"} onValue={set("end")} />
          <Num label="Громкость не выше (0–10)" placeholder="3" value={s().settings?.max_level} onValue={set("max_level")} />
          <Num label="Голос, % от обычного" placeholder="60" value={s().settings?.tts_percent} onValue={set("tts_percent")} />
        </div>
      </Show>
    </>
  );
}

const SOURCES: Record<string, readonly [string, string]> = {
  tavily: ["Tavily", "поисковый API, ключ — в Подключениях"],
  model: ["Модель с поиском", "LLM с доступом в интернет, настройки ниже"],
  alice: ["Алиса Яндекса", "нужен включённый провайдер «Алиса»"],
};
const DEFAULT_SOURCES: ReadonlyArray<string> = ["tavily", "model"];
const aliceOn = (): boolean => Object.values(cfg.providers ?? {}).some((p) => p.kind === "alice" && p.enabled);

/** web_search's sources: the checked ones are asked top to bottom. */
function SearchSources(props: { value?: Array<string>; onValue: (value: Array<string> | undefined) => void }): JSX.Element {
  const order = (): ReadonlyArray<string> => props.value ?? DEFAULT_SOURCES;
  const rows = (): Array<string> => [...order(), ...Object.keys(SOURCES).filter((id) => !order().includes(id))];
  const write = (next: Array<string>): void => props.onValue(JSON.stringify(next) === JSON.stringify(DEFAULT_SOURCES) ? undefined : next);
  const toggleSource = (id: string, on: boolean): void => write(on ? [...order(), id] : order().filter((x) => x !== id));
  const shift = (i: number, by: number): void => {
    const next = [...order()];
    move(next, i, by);
    write(next);
  };
  return (
    <>
      <h3>Где искать</h3>
      <ul class="sources">
        <For each={rows()}>
          {(id) => {
            const i = (): number => order().indexOf(id);
            const [title, hint] = SOURCES[id] ?? [id, "неизвестный источник"];
            const skipped = (): boolean => id === "alice" && i() >= 0 && !aliceOn();
            return (
              <li>
                <Check
                  label={i() >= 0 ? `${i() + 1}. ${title}` : title}
                  value={i() >= 0}
                  disabled={i() >= 0 && order().length === 1}
                  onValue={(on) => toggleSource(id, on)}
                />
                <span class={["hint", "grow", { bad: skipped() }]}>{skipped() ? "провайдер «Алиса» выключен — пропускается" : hint}</span>
                <Show when={i() >= 0}>
                  <MoveButtons i={i()} n={order().length} onMove={(by) => shift(i(), by)} />
                </Show>
              </li>
            );
          }}
        </For>
      </ul>
      <p class="hint">
        Отмеченные спрашиваются сверху вниз: следующий — если предыдущий не ответил. Чтобы модель сама спрашивала Алису, есть отдельный
        навык <a href={href("skills", "skill", "search", "alice")}>«Спросить Алису»</a>.
      </p>
    </>
  );
}

function ImportPreview(props: { p: PluginCheckResponse; onClose: () => void }): JSX.Element {
  const p = props.p;
  const conns = Object.entries(p.plugin.connections ?? {}).map(
    ([id, c]) =>
      `${id} (${c.type === "mcp" ? "MCP-сервер " : ""}${c.base_url ?? ""}${c.allow_private ? ", домашняя сеть" : ""}${c.auth ? ", нужен секрет" : ""})`,
  );
  const skills = Object.entries(p.plugin.skills ?? {}).map(
    ([id, s]) => `${s.title ?? id} (${id}: ${(s.tools ?? []).join(", ") || "только инструкция"})`,
  );
  const scripts = Object.entries(p.plugin.tools ?? {}).filter(([, t]) => t.implementation?.kind === "rhai");
  const add = (): void => {
    edit((c) => {
      c.plugins ??= {};
      c.plugins[p.id] = p.plugin;
    });
    say({ text: `Пакет «${p.plugin.title ?? p.id}» добавлен. Он заработает после сохранения.` });
    props.onClose();
  };
  return (
    <div class="card">
      <b>
        Пакет «{p.plugin.title ?? p.id}» ({p.id}) {p.replaces ? "заменит уже установленный" : "добавит"}:
      </b>
      <dl class="facts">
        <div>
          <dt>Подключения</dt>
          <dd>{conns.join("; ") || "—"}</dd>
        </div>
        <div>
          <dt>Навыки</dt>
          <dd>{skills.join("; ") || "—"}</dd>
        </div>
        <div>
          <dt>Инструменты</dt>
          <dd>{Object.keys(p.plugin.tools ?? {}).join(", ") || "—"}</dd>
        </div>
      </dl>
      <For each={scripts}>
        {([name, t]) => (
          <div class="tryout">
            <b>
              Скрипт инструмента {name} — обращается к: {(t.uses ?? []).join(", ") || "ничему"}
            </b>
            <CodeArea label="Код Rhai, прочитайте его перед добавлением" value={t.implementation?.script} readOnly rows={10} />
          </div>
        )}
      </For>
      <p class="hint">
        Пакет проверен stationd и попадёт в конфиг после «Сохранить». Секреты подключений в пакет не входят: задайте их в{" "}
        <a href={href("connections")}>Подключениях</a>.
      </p>
      <div class="bar end">
        <button type="button" onClick={props.onClose}>
          Отменить
        </button>
        <button type="button" class="primary" onClick={add}>
          Добавить
        </button>
      </div>
    </div>
  );
}
