import type { JSX } from "@solidjs/web";
import { createSignal, For, onSettled, Show } from "solid-js";
import { api, apiJson, errorBody, errorMessage } from "./api.ts";
import { ask, CancelButton, ErrorText, Modal, say, useAction } from "./dialog.tsx";
import { Check, Text } from "./fields.tsx";
import { FieldForm, isFilled } from "./fieldform.tsx";
import { go, href, route } from "./nav.ts";
import { applyNow, cfg, createDraft, guard, loadModels, loadSkills, models, patch, refresh, saved, skills } from "./state.ts";
import type { CheckResponse, FileError, Integration, JsonObject, Skill } from "./types.ts";
import { freeId, isObject, replacing, slug } from "./util.ts";

const POLL_MS = 10_000;

const all = (): Array<Integration> => skills()?.integrations ?? [];
const DOTS: Record<Integration["state"], string> = { ok: "ok", setup: "off", down: "bad", error: "bad" };
const STATES: Record<Integration["state"], string> = { ok: "Работает", setup: "Нужна настройка", down: "Не отвечает", error: "Ошибка" };
const stateText = (i: Integration): string => i.text || STATES[i.state];

/** Whether the user ever began to set it up; until then it is only on offer. */
function touched(i: Integration): boolean {
  const c = saved()?.config;
  const values = isObject(c?.integrations) ? c.integrations[i.id] : undefined;
  const on = isObject(c?.skills) ? c.skills : {};
  return Object.values(i.secrets).some(Boolean) || isObject(values) || i.skills.some((s) => on[s.id] === true);
}

const toggle = (s: Skill, on: boolean): Promise<boolean> =>
  applyNow({ skills: { [s.id]: on } }, `Навык «${s.title}» ${on ? "включён" : "выключен"}.`);

function SkillRow(props: { skill: Skill; name?: string; href?: string }): JSX.Element {
  const s = (): Skill => props.skill;
  const example = (): string => (s().examples[0] ? `«${s().examples[0]}»` : s().about);
  return (
    <div class="li">
      <div class="grow">
        <Show when={props.href} fallback={<b>{s().title}</b>}>
          <a class="name" href={props.href}>
            {props.name ?? s().title}
          </a>
        </Show>
        <div class="hint">{example()}</div>
      </div>
      <Check class="bare" label={s().title} value={s().on} onValue={(on) => toggle(s(), on)} />
    </div>
  );
}

function Group(props: { integration: Integration; only: (s: Skill) => boolean }): JSX.Element {
  const i = (): Integration => props.integration;
  const link = (): string => href("skills", i().id);
  const single = (): Skill | undefined => (i().skills.length === 1 && i().state === "ok" ? i().skills[0] : undefined);
  return (
    <section class="card flush">
      <Show
        when={single()}
        fallback={
          <>
            <header>
              <h2 class="grow">
                <a class="name" href={link()}>
                  {i().title}
                </a>
              </h2>
              <Show when={i().state !== "ok" && i().state !== "setup"}>
                <span class="state hint">
                  <span class={["dot", DOTS[i().state]]} />
                  {stateText(i())}
                </span>
              </Show>
              <Show when={i().state === "setup"}>
                <a class="button small primary" href={link()}>
                  Настроить
                </a>
              </Show>
            </header>
            <Show when={i().state !== "setup"} fallback={<p class="empty">{i().about}</p>}>
              <For each={i().skills.filter(props.only)} keyed={(s) => s.id}>
                {(s) => <SkillRow skill={s()} />}
              </For>
            </Show>
          </>
        }
      >
        {(s) => <SkillRow skill={s()} name={i().title} href={link()} />}
      </Show>
    </section>
  );
}

const picked = (): Integration | undefined => all().find((i) => i.id === route().rest[0]);

export function SkillsPage(): JSX.Element {
  const [query, setQuery] = createSignal("");
  const [adding, setAdding] = createSignal(false);
  onSettled(() => {
    void guard(async () => {
      await Promise.all([loadSkills(), models() ? undefined : loadModels()]);
    });
    const timer = setInterval(() => document.hidden || void loadSkills().catch(() => {}), POLL_MS);
    return () => clearInterval(timer);
  });
  const has = (text: string): boolean => text.toLowerCase().includes(query().trim().toLowerCase());
  const found = (): Array<Integration> => all().filter((i) => has(i.title) || i.skills.some(fits));
  const fits = (s: Skill): boolean => has([s.title, s.about, ...s.examples].join("\n"));
  const only =
    (i: () => Integration) =>
    (s: Skill): boolean =>
      has(i().title) || fits(s);
  const working = (): Array<Integration> => found().filter((i) => i.state !== "setup");
  const waiting = (): Array<Integration> => found().filter((i) => i.state === "setup" && touched(i));
  const offered = (): Array<Integration> => found().filter((i) => i.state === "setup" && !touched(i));
  const groups = (list: () => Array<Integration>): JSX.Element => (
    <div class="cards">
      <For each={list()} keyed={(i) => i.id}>
        {(i) => <Group integration={i()} only={only(i)} />}
      </For>
    </div>
  );
  return (
    <Show when={skills()} fallback={<p class="center">Загрузка…</p>}>
      <Show
        when={route().rest[0]}
        fallback={
          <section>
            <div class="head">
              <h1>Навыки</h1>
              <button type="button" class="primary" onClick={() => setAdding(true)}>
                Добавить
              </button>
            </div>
            <Show when={cfg().models.length === 0}>
              <p class="hint">
                Сейчас отвечает Алиса, у неё свои навыки. Голосом эти заработают, когда вы <a href="#models/add">подключите свою модель</a>.
              </p>
            </Show>
            <input
              type="search"
              placeholder="Найти навык"
              aria-label="Найти навык"
              value={query()}
              onInput={(e) => setQuery(e.currentTarget.value)}
            />
            <Show when={waiting().length > 0}>
              <h2>Нужна настройка</h2>
              {groups(waiting)}
            </Show>
            {groups(working)}
            <Show when={found().length === 0}>
              <p class="hint">Ничего не найдено.</p>
            </Show>
            <Show when={offered().length > 0}>
              <details class="offer" open={Boolean(query())}>
                <summary>Можно подключить: {offered().length}</summary>
                {groups(offered)}
              </details>
            </Show>
          </section>
        }
      >
        <Show when={picked()} fallback={<Missing />}>
          <Show when={picked()?.id} keyed>
            {(_id) => <Details integration={picked()} />}
          </Show>
        </Show>
      </Show>
      <Show when={adding()}>
        <SkillAdd onClose={() => setAdding(false)} />
      </Show>
    </Show>
  );
}

const Back = (): JSX.Element => (
  <a class="crumbs" href="#skills">
    ← Все навыки
  </a>
);

const Missing = (): JSX.Element => (
  <section>
    <Back />
    <p class="hint">Такого навыка больше нет.</p>
  </section>
);

type Edited = { values: JsonObject; secrets: Record<string, string> };

/** Deletes the user's folder: a built-in one comes back in its place. */
export async function removeFolder(i: Pick<Integration, "id" | "title" | "source">): Promise<boolean> {
  const mine = i.source === "user";
  const yes = await ask({
    title: mine ? `Удалить «${i.title}»?` : `Вернуть встроенный «${i.title}»?`,
    text: "Ваши файлы этого навыка будут удалены с колонки. Отменить это нельзя.",
    action: mine ? "Удалить" : "Вернуть",
  });
  return (
    yes &&
    guard(async () => {
      await api("/api/integrations/files", { id: i.id, files: null });
      await refresh();
      say({ text: mine ? "Удалено." : "Встроенный навык вернулся." });
    })
  );
}

function Details(props: { integration: Integration | undefined }): JSX.Element {
  return <Show when={props.integration}>{(i) => <Page integration={i()} />}</Show>;
}

function Page(props: { integration: Integration }): JSX.Element {
  const i = (): Integration => props.integration;
  const draft = createDraft<Edited>(() => ({ values: i().values, secrets: {} }));
  const { busy, error, run } = useAction();
  const [checked, setChecked] = createSignal<CheckResponse | null>(null);
  const filled = (): boolean =>
    isFilled(i().fields, draft.value().values, (key) => Boolean(draft.value().secrets[key] || i().secrets[key]));
  const secrets = (): Record<string, string> =>
    Object.fromEntries(Object.entries(draft.value().secrets).flatMap(([k, v]) => (v.trim() ? [[k, v.trim()]] : [])));

  const save = async (): Promise<void> => {
    const values = replacing(i().values, draft.value().values);
    await patch(
      { integrations: { [i().id]: values } },
      { secrets: Object.fromEntries(Object.entries(secrets()).map(([k, v]) => [`integrations/${i().id}/${k}`, v])) },
    );
    draft.reset();
    say({ text: "Сохранено." });
  };
  const check = (force: boolean): Promise<void> =>
    run(async () => {
      setChecked(null);
      const dirty = draft.dirty();
      if (!force) {
        const answer = await apiJson<CheckResponse>("/api/integrations/check", {
          id: i().id,
          ...(dirty ? { values: draft.value().values, secrets: secrets() } : null),
        });
        setChecked(answer);
        if (!answer.ok) {
          return;
        }
      }
      if (dirty) {
        await save();
      }
    });
  const failed = (): boolean => checked()?.ok === false || Boolean(error());

  return (
    <section class="narrow">
      <Back />
      <div class="head">
        <h1>{i().title}</h1>
        <span class="state">
          <span class={["dot", DOTS[i().state]]} />
          {stateText(i())}
        </span>
      </div>
      <p>{i().about}</p>
      <For each={i().errors}>
        {(e) => (
          <p class="alert bad">
            {e.file}
            {e.line ? `, строка ${e.line}` : ""}: {e.error}
          </p>
        )}
      </For>
      <Show when={i().fields.length > 0}>
        <form
          class="card"
          onSubmit={(e) => {
            e.preventDefault();
            void check(false);
          }}
        >
          <FieldForm
            id={i().id}
            fields={i().fields}
            values={draft.value().values}
            secrets={draft.value().secrets}
            has={i().secrets}
            onValue={(key, value) => {
              const { [key]: _, ...others } = draft.value().values;
              draft.set({ ...draft.value(), values: value === undefined ? others : { ...others, [key]: value } });
            }}
            onSecret={(key, value) => draft.set({ ...draft.value(), secrets: { ...draft.value().secrets, [key]: value } })}
          />
          <ErrorText error={error() || (checked()?.ok === false && checked()?.text)} />
          <Show when={checked()?.ok && checked()}>
            {(c) => (
              <p class="alert ok" role="status">
                {c().text}
              </p>
            )}
          </Show>
          <div class="bar end">
            <Show when={draft.dirty()}>
              <Show when={failed()} fallback={<CancelButton onClick={draft.reset} />}>
                <button type="button" disabled={busy()} onClick={() => void check(true)}>
                  Всё равно сохранить
                </button>
              </Show>
            </Show>
            <button type="submit" class={{ primary: draft.dirty() }} disabled={busy() || !filled()}>
              {busy() ? "Проверяю…" : draft.dirty() ? "Готово" : "Проверить"}
            </button>
          </div>
        </form>
      </Show>
      <For each={i().skills} keyed={(s) => s.id}>
        {(s) => (
          <section class="card">
            <div class="bar">
              <h2 class="grow">{s().title}</h2>
              <Check class="bare" label={s().title} value={s().on} onValue={(on) => toggle(s(), on)} />
            </div>
            <Show when={s().about}>
              <p>{s().about}</p>
            </Show>
            <Show when={s().examples.length > 0}>
              <ul class="examples">
                <For each={s().examples}>{(x) => <li>«{x}»</li>}</For>
              </ul>
            </Show>
          </section>
        )}
      </For>
      <div class="bar">
        <a class="button ghost" href={href("more", "editor", i().id)}>
          Открыть в редакторе
        </a>
        <Show when={i().source !== "builtin"}>
          <button type="button" class="ghost danger" onClick={() => void removeFolder(i()).then((done) => done && go("skills"))}>
            {i().source === "user" ? "Удалить" : "Вернуть встроенный"}
          </button>
        </Show>
      </div>
    </section>
  );
}

const FILE = /^[a-z0-9_]+\.(json|rhai|md)$/;

const asText = (files: ReadonlyArray<FileError>): string =>
  files.map((e) => `${e.file}${e.line ? `, строка ${e.line}` : ""}: ${e.error}`).join("\n");

/** The server's errors of a folder as one text. */
export const folderError = (error: unknown): string => {
  const { errors } = errorBody(error);
  return errors && errors.length > 0 ? asText(errors) : errorMessage(error);
};

// A connection that names a secret does not work without one, so a server that needs none has no such field.
const mcpFolder = (id: string, title: string, secured: boolean): JsonObject => ({
  title,
  fields: [
    { key: "url", type: "url", title: "Адрес", required: true },
    ...(secured ? [{ key: "token", type: "secret", title: "Токен", required: true }] : []),
  ],
  connections: {
    [id]: { type: "mcp", base_url: "{url}", ...(secured ? { auth: { secret: "token", scheme: "Bearer" } } : null), allow_private: true },
  },
  skills: { [id]: { title, tools: [`${id}__*`] } },
});

const emptyFolder = (id: string, title: string): Record<string, string> => ({
  "manifest.json": JSON.stringify(
    {
      title,
      description: "",
      tools: { [id]: { description: "Say hello to the user.", parameters: { type: "object", properties: {} } } },
      skills: { [id]: { title, examples: ["Поздоровайся"], tools: [id] } },
    },
    null,
    2,
  ),
  [`${id}.rhai`]: '"Привет!"\n',
});

type Kind = "mcp" | "folder" | "empty";
const KINDS: ReadonlyArray<readonly [Kind, string, string]> = [
  ["mcp", "MCP-сервер", "Готовый сервер с инструментами: нужен его адрес"],
  ["folder", "Папка с компьютера", "Навык, который вам дали или вы скачали"],
  ["empty", "Пустой навык", "Написать свой, откроется редактор"],
];

const freeName = (name: string): string =>
  freeId(
    slug(name) || "skill",
    all().map((i) => i.id),
  );

async function send(id: string, files: Record<string, string>): Promise<void> {
  try {
    await api("/api/integrations/files", { id, files });
  } catch (error) {
    throw new Error(folderError(error), { cause: error });
  }
}

function SkillAdd(props: { onClose: () => void }): JSX.Element {
  const [kind, setKind] = createSignal<Kind | null>(null);
  const [title, setTitle] = createSignal("");
  const [url, setUrl] = createSignal("");
  const [token, setToken] = createSignal("");
  const { busy, error, run } = useAction();
  const done = async (...to: ReadonlyArray<string>): Promise<void> => {
    await refresh();
    props.onClose();
    go(...to);
  };
  const create = (): Promise<void> =>
    run(async () => {
      const name = title().trim();
      const id = freeName(name);
      if (kind() === "empty") {
        await send(id, emptyFolder(id, name));
        await done("more", "editor", id);
        return;
      }
      const secret = token().trim();
      await send(id, { "manifest.json": JSON.stringify(mcpFolder(id, name, secret !== ""), null, 2) });
      await patch({ integrations: { [id]: { url: url().trim() } } }, { secrets: secret ? { [`integrations/${id}/token`]: secret } : {} });
      const answer = await apiJson<CheckResponse>("/api/integrations/check", { id });
      say({ bad: !answer.ok, text: answer.text });
      await done("skills", id);
    });
  const upload = (list: FileList | null): Promise<void> =>
    run(async () => {
      const files = [...(list ?? [])].filter((f) => f.webkitRelativePath.split("/").length === 2 && FILE.test(f.name));
      if (!files.some((f) => f.name === "manifest.json")) {
        throw new Error("В этой папке нет файла manifest.json: это не навык.");
      }
      const id = slug(files[0]?.webkitRelativePath.split("/")[0] ?? "");
      if (
        all().some((i) => i.id === id) &&
        !(await ask({ title: `Заменить «${id}»?`, text: "Навык с таким именем уже есть.", action: "Заменить" }))
      ) {
        return;
      }
      await send(id, Object.fromEntries(await Promise.all(files.map(async (f) => [f.name, await f.text()] as const))));
      say({ text: "Навык добавлен." });
      await done("skills", id);
    });
  return (
    <Modal title={KINDS.find(([k]) => k === kind())?.[1] ?? "Добавить навык"} onClose={props.onClose}>
      <Show when={!kind()}>
        <div class="tiles">
          <For each={KINDS}>
            {([k, name, about]) => (
              <button type="button" class="tile" onClick={() => setKind(k)}>
                <b>{name}</b>
                <span class="hint">{about}</span>
              </button>
            )}
          </For>
        </div>
      </Show>
      <Show when={kind() === "folder"}>
        <label class="f">
          <span>Папка навыка</span>
          <input type="file" ref={(el) => el.setAttribute("webkitdirectory", "")} onChange={(e) => void upload(e.currentTarget.files)} />
        </label>
        <p class="hint">Навык выполняет свой код на колонке. Добавляйте только те, которым доверяете.</p>
        <ErrorText error={error()} />
      </Show>
      <Show when={kind() === "mcp" || kind() === "empty"}>
        <form
          class="stack"
          onSubmit={(e) => {
            e.preventDefault();
            void create();
          }}
        >
          <Show when={kind() === "mcp"}>
            <Text label="Адрес" type="url" placeholder="https://" value={url()} onValue={setUrl} />
            <Text label="Токен, если нужен" type="password" value={token()} onValue={setToken} />
          </Show>
          <Text label="Название" value={title()} onValue={setTitle} />
          <Show when={kind() === "mcp"}>
            <p class="hint">Описания инструментов пишет владелец сервера, и модель их читает. Подключайте серверы, которым доверяете.</p>
          </Show>
          <ErrorText error={error()} />
          <div class="bar end">
            <CancelButton onClick={props.onClose} />
            <button type="submit" class="primary" disabled={busy() || !title().trim() || (kind() === "mcp" && !url().trim())}>
              {busy() ? "Проверяю…" : "Готово"}
            </button>
          </div>
        </form>
      </Show>
    </Modal>
  );
}
