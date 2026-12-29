import type { JSX } from "@solidjs/web";
import { createEffect, createSignal, For, onSettled, Show } from "solid-js";
import { api, apiJson, errorBody } from "./api.ts";
import { Combo } from "./combo.tsx";
import { ErrorText, useAction } from "./dialog.tsx";
import { CodeArea, JsonField, SaveBar } from "./fields.tsx";
import { go, href, route } from "./nav.ts";
import { folderError, removeFolder } from "./skills.tsx";
import { createDraft, guard, loadSkills, refresh, skills } from "./state.ts";
import type { FileError, FilesResponse, Integration, JsonObject, TryResponse } from "./types.ts";

// The first segment after `#more/editor` is the folder, the second one the file.
const folder = (): string => route().rest[1] ?? "";
const NAME = /^[a-z0-9_]+\.(json|rhai|md)$/;
const SOURCES: Record<Integration["source"], string> = {
  builtin: "Встроенный. Первое сохранение сделает вашу копию.",
  user: "Ваш навык.",
  override: "Ваша копия встроенного навыка.",
};

const list = (): Array<Integration> => skills()?.integrations ?? [];

export function Editor(): JSX.Element {
  const [files, setFiles] = createSignal<FilesResponse | null>(null);
  onSettled(() => {
    void guard(loadSkills);
  });
  const load = (id: string): Promise<boolean> =>
    guard(async () => {
      const answer = await apiJson<FilesResponse>(`/api/integrations/files?id=${encodeURIComponent(id)}`);
      if (id === folder()) {
        setFiles(answer);
      }
    });
  createEffect(folder, (id) => {
    if (id) {
      void load(id);
    }
  });
  const integration = (): Integration | undefined => list().find((i) => i.id === folder());
  return (
    <>
      <Combo
        label="Навык"
        value={folder()}
        items={list().map((i) => ({ value: i.id, title: i.title, hint: i.source === "builtin" ? i.id : `${i.id} · изменён` }))}
        onValue={(id) => go("more", "editor", id)}
      />
      <Show when={files()?.id === folder() && files()} keyed>
        {(f) => <Folder files={f} integration={integration()} reload={() => load(f.id)} />}
      </Show>
    </>
  );
}

function Folder(props: { files: FilesResponse; integration: Integration | undefined; reload: () => Promise<boolean> }): JSX.Element {
  // Only what differs from the speaker; null is a deleted file.
  const draft = createDraft<Record<string, string | null>>(() => ({}));
  const [errors, setErrors] = createSignal<Array<FileError>>([]);
  const [name, setName] = createSignal("");
  const all = (): Record<string, string> =>
    Object.fromEntries(Object.entries({ ...props.files.files, ...draft.value() }).flatMap(([k, v]) => (v === null ? [] : [[k, v]])));
  const names = (): Array<string> => Object.keys(all()).toSorted((a, b) => a.localeCompare(b));
  const file = (): string => {
    const wanted = route().rest[2] ?? "";
    return names().includes(wanted) ? wanted : (names()[0] ?? "");
  };
  const problem = (): FileError | undefined => [...errors(), ...(props.integration?.errors ?? [])].find((e) => e.file === file());
  const write = (key: string, text: string | null): void => {
    setErrors([]);
    draft.set({ ...draft.value(), [key]: text });
  };
  const save = async (): Promise<void> => {
    try {
      await api("/api/integrations/files", { id: props.files.id, files: draft.value() });
    } catch (error) {
      setErrors(errorBody(error).errors ?? []);
      throw new Error(folderError(error), { cause: error });
    }
    await Promise.all([refresh(), props.reload()]);
  };
  const add = (): void => {
    write(name().trim(), "");
    go("more", "editor", props.files.id, name().trim());
    setName("");
  };
  return (
    <>
      <div class="bar">
        <span class="hint grow">
          {SOURCES[props.files.source]}
          {props.integration?.newer_builtin ? " Встроенный с тех пор обновился." : ""}
        </span>
        <a class="button small" href={href("skills", props.files.id)}>
          Настройки навыка
        </a>
        <Show when={props.files.source !== "builtin"}>
          <button
            type="button"
            class="small danger"
            onClick={() =>
              void removeFolder({ id: props.files.id, source: props.files.source, title: props.integration?.title ?? props.files.id }).then(
                (done) => (done ? (props.files.source === "user" ? go("more", "editor") : void props.reload()) : undefined),
              )
            }
          >
            {props.files.source === "user" ? "Удалить навык" : "Вернуть встроенный"}
          </button>
        </Show>
      </div>
      <nav class="seg" aria-label="Файлы">
        <For each={names()}>
          {(n) => (
            <a href={href("more", "editor", props.files.id, n)} aria-current={n === file() ? "page" : undefined}>
              {n}
              {n in draft.value() ? " •" : ""}
            </a>
          )}
        </For>
      </nav>
      <CodeArea
        label={file()}
        value={all()[file()] ?? ""}
        rows={22}
        error={problem()?.error}
        errorLine={problem()?.line}
        onValue={(text) => write(file(), text)}
      />
      <div class="bar">
        <input
          class="grow"
          aria-label="Имя нового файла"
          placeholder="new_tool.rhai"
          value={name()}
          onInput={(e) => setName(e.currentTarget.value)}
        />
        <button type="button" disabled={!NAME.test(name().trim()) || names().includes(name().trim())} onClick={add}>
          Новый файл
        </button>
        <Show when={file() !== "manifest.json"}>
          <button type="button" class="danger" onClick={() => write(file(), null)}>
            Удалить файл
          </button>
        </Show>
      </div>
      <TryOut id={props.files.id} files={all} integration={props.integration} />
      <SaveBar draft={draft} onSave={save} />
    </>
  );
}

const shown = (v: unknown): string => (typeof v === "string" ? v : JSON.stringify(v, null, 2));

/** Runs one tool once with the edited files; the speaker itself does nothing. */
function TryOut(props: { id: string; files: () => Record<string, string>; integration: Integration | undefined }): JSX.Element {
  const [tool, setTool] = createSignal("");
  const [args, setArgs] = createSignal<JsonObject | undefined>();
  const [out, setOut] = createSignal<TryResponse | null>(null);
  const { busy, error, run } = useAction();
  const tools = (): Array<string> =>
    Object.keys(props.files()).flatMap((n) => (n.endsWith(".rhai") && n !== "lib.rhai" ? [n.replace(/\.rhai$/, "")] : []));
  const chosen = (): string => (tools().includes(tool()) ? tool() : (tools()[0] ?? ""));
  const held = (): string | undefined => props.integration?.tools.find((t) => t.name === chosen())?.held;
  return (
    <Show when={tools().length > 0}>
      <section class="card">
        <h2>Попробовать</h2>
        <p class="hint">Скрипт выполнится один раз, с правками. Запросы в сеть настоящие, а колонка ничего не сделает.</p>
        <Combo label="Инструмент" value={chosen()} items={tools().map((t) => ({ value: t, title: t }))} onValue={setTool} />
        <Show when={held()}>
          <p class="alert warn">Модели он сейчас не предлагается: {held()}</p>
        </Show>
        <JsonField label="Аргументы, JSON" placeholder='{"query": "погода"}' value={args()} onValue={(v) => void setArgs(() => v)} />
        <div class="bar end">
          <button
            type="button"
            class="primary"
            disabled={busy()}
            onClick={() =>
              void run(async () => {
                setOut(null);
                setOut(
                  await apiJson<TryResponse>("/api/integrations/try", {
                    id: props.id,
                    files: props.files(),
                    tool: chosen(),
                    args: args() ?? {},
                  }),
                );
              })
            }
          >
            {busy() ? "Выполняю…" : "Выполнить"}
          </button>
        </div>
        <ErrorText error={error()} />
        <Show when={out()}>
          {(o) => (
            <div class="stack" aria-live="polite">
              <Show when={o().error} fallback={<pre class="raw">{shown(o().result)}</pre>}>
                <p class="alert bad">
                  {o().file ? `${o().file}, строка ${o().line}: ` : ""}
                  {o().error}
                </p>
              </Show>
              <Show when={o().logs.length > 0}>
                <pre class="raw hint">{o().logs.join("\n")}</pre>
              </Show>
              <p class="hint">{o().ms} мс</p>
            </div>
          )}
        </Show>
      </section>
    </Show>
  );
}
