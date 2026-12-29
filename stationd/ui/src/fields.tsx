import type { JSX } from "@solidjs/web";
import type { Accessor } from "solid-js";
import { createEffect, createSignal, For, Show } from "solid-js";
import { errorMessage, parseJson } from "./api.ts";
import { CancelButton, ErrorText, say, useAction } from "./dialog.tsx";
import { highlight } from "./rhai.ts";
import type { Draft } from "./state.ts";
import type { JsonObject, JsonValue } from "./types.ts";
import { isObject } from "./util.ts";

export const Ico = (props: { d: string }): JSX.Element => (
  <svg class="icon" viewBox="0 0 24 24" aria-hidden="true">
    <path d={props.d} />
  </svg>
);

type IconButtonProps = { class?: string; label: string; d: string; disabled?: boolean; open?: boolean; onClick: () => void };

export const IconButton = (props: IconButtonProps): JSX.Element => (
  <button
    type="button"
    class={["ghost icon-btn", props.class]}
    aria-label={props.label}
    title={props.label}
    aria-expanded={props.open === undefined ? undefined : props.open ? "true" : "false"}
    disabled={props.disabled}
    onClick={props.onClick}
  >
    <Ico d={props.d} />
  </button>
);

type About = { class?: string; label: string; help?: JSX.Element; error?: string | false };

function Labelled(props: About & { children: JSX.Element }): JSX.Element {
  return (
    <label class={["f", props.class]}>
      <span>{props.label}</span>
      {props.children}
      <Show when={props.error}>
        <em class="bad">{props.error}</em>
      </Show>
      <Show when={props.help}>
        <small class="hint">{props.help}</small>
      </Show>
    </label>
  );
}

type TextProps = About & { type?: string; value?: string; placeholder?: string; onValue: (value: string) => void };

/** One line; a `url` gets its `http://` when it is left out. */
export function Text(props: TextProps): JSX.Element {
  const url = (): boolean => props.type === "url";
  return (
    <Labelled {...props}>
      <input
        type={url() ? "text" : (props.type ?? "text")}
        inputmode={url() ? "url" : undefined}
        value={props.value ?? ""}
        placeholder={props.placeholder ?? ""}
        autocomplete={props.type === "password" ? "new-password" : "off"}
        aria-invalid={props.error ? "true" : undefined}
        onInput={(e) => props.onValue(e.currentTarget.value)}
        onChange={(e) => {
          const typed = e.currentTarget.value.trim();
          if (url() && typed && !typed.includes("://")) {
            props.onValue(`http://${typed}`);
          }
        }}
      />
    </Labelled>
  );
}

type NumProps = About & {
  value?: number;
  placeholder?: string;
  min?: number;
  max?: number;
  onValue: (value: number | undefined) => void;
};

// Empty means "not set": the server then applies its default.
export const Num = (props: NumProps): JSX.Element => (
  <Labelled {...props}>
    <input
      type="number"
      inputmode="decimal"
      step="any"
      min={props.min}
      max={props.max}
      value={props.value ?? ""}
      placeholder={props.placeholder ?? ""}
      onInput={(e) => {
        const v = e.currentTarget.value.trim();
        props.onValue(v === "" ? undefined : Number(v));
      }}
    />
  </Labelled>
);

type AreaProps = About & { mono?: boolean; rows?: number; value?: string; placeholder?: string; onValue: (value: string) => void };

export const Area = (props: AreaProps): JSX.Element => (
  <Labelled {...props} class="wide">
    <textarea
      class={{ mono: props.mono }}
      rows={props.rows ?? 3}
      value={props.value ?? ""}
      placeholder={props.placeholder ?? ""}
      aria-invalid={props.error ? "true" : undefined}
      onInput={(e) => props.onValue(e.currentTarget.value)}
    />
  </Labelled>
);

type ParsedProps<T> = {
  label: string;
  rows?: number;
  placeholder?: string;
  value: T | undefined;
  format: (value: T | undefined) => string;
  /** Throws an `Error` that says what is wrong with the text. */
  parse: (text: string) => T | undefined;
  onValue: (value: T | undefined) => void;
};

/** A value edited as text; text that does not parse is marked and never becomes the value. */
function Parsed<T>(props: ParsedProps<T>): JSX.Element {
  const [text, setText] = createSignal<string | null>(null);
  const [error, setError] = createSignal("");
  return (
    <Area
      mono
      label={props.label}
      rows={props.rows ?? 4}
      placeholder={props.placeholder}
      value={text() ?? props.format(props.value)}
      error={error()}
      onValue={(v) => {
        setText(v);
        try {
          const parsed = props.parse(v);
          setError("");
          props.onValue(parsed);
        } catch (error) {
          setError(errorMessage(error));
        }
      }}
    />
  );
}

type JsonFieldProps = Pick<ParsedProps<JsonObject>, "label" | "placeholder" | "value" | "onValue">;

const parseObject = (text: string): JsonObject | undefined => {
  if (!text.trim()) {
    return undefined;
  }
  let value: JsonValue;
  try {
    value = parseJson<JsonValue>(text);
  } catch {
    throw new Error("Это не JSON");
  }
  if (!isObject(value)) {
    throw new Error("Нужен объект в фигурных скобках");
  }
  return value;
};

export const JsonField = (props: JsonFieldProps): JSX.Element => (
  <Parsed<JsonObject> rows={2} {...props} format={(v) => (v ? JSON.stringify(v) : "")} parse={parseObject} />
);

type PairsProps = Pick<ParsedProps<Record<string, string>>, "label" | "value" | "onValue">;

const parsePairs = (text: string): Record<string, string> | undefined => {
  const lines = text.split("\n").filter((line) => line.trim());
  const pairs = lines.map((line): [string, string] => {
    const at = line.indexOf("=");
    const name = line.slice(0, Math.max(0, at)).trim();
    const value = line.slice(at + 1).trim();
    if (!name || !value) {
      throw new Error(`Нужно «название = значение»: ${line.trim()}`);
    }
    return [name, value];
  });
  return pairs.length > 0 ? Object.fromEntries(pairs) : undefined;
};

const formatPairs = (v: Record<string, string> | undefined): string =>
  Object.entries(v ?? {})
    .map((pair) => pair.join(" = "))
    .join("\n");

/** "name = value" per line. */
export const Pairs = (props: PairsProps): JSX.Element => (
  <Parsed<Record<string, string>> {...props} placeholder="название = значение" format={formatPairs} parse={parsePairs} />
);

type CheckProps = {
  class?: string;
  label: string;
  value?: boolean;
  /** Resolves to false when the change was refused: the switch goes back. */
  onValue: (value: boolean) => void | Promise<boolean>;
};

export function Check(props: CheckProps): JSX.Element {
  return (
    <label class={["check", props.class]}>
      <input
        type="checkbox"
        role="switch"
        checked={Boolean(props.value)}
        onChange={(e) => {
          const box = e.currentTarget;
          void Promise.resolve(props.onValue(box.checked)).then((done) => {
            if (done === false) {
              box.checked = Boolean(props.value);
            }
          });
        }}
      />
      <span>{props.label}</span>
    </label>
  );
}

type SelectProps<T extends string> = {
  label: string;
  options: ReadonlyArray<T>;
  labels: Partial<Record<T, string>>;
  /** The choice of nothing, if there is one. */
  empty?: string;
  value?: T | "";
  onValue: (value: T | "") => void;
};

export function Select<T extends string>(props: SelectProps<T>): JSX.Element {
  return (
    <Labelled label={props.label}>
      <select onChange={(e) => props.onValue(props.options.find((o) => o === e.currentTarget.value) ?? "")}>
        <Show when={props.empty}>
          <option value="" selected={!props.value}>
            {props.empty}
          </option>
        </Show>
        <For each={props.options}>
          {(o) => (
            <option value={o} selected={o === props.value}>
              {props.labels[o] ?? o}
            </option>
          )}
        </For>
      </select>
    </Labelled>
  );
}

const isNode = (target: EventTarget | null): target is Node => target !== null && "nodeType" in target;

type ListEditorProps = { label: string; add?: string; value?: Array<string>; onValue: (value: Array<string>) => void };

/** Short texts, one field each, such as example phrases. */
export function ListEditor(props: ListEditorProps): JSX.Element {
  let box: HTMLDivElement | undefined;
  const items = (): Array<string> => props.value ?? [];
  const without = (i: number): void => props.onValue(items().filter((_, j) => j !== i));
  const add = (): void => {
    props.onValue([...items(), ""]);
    requestAnimationFrame(() => [...(box?.querySelectorAll("input") ?? [])].at(-1)?.focus());
  };
  return (
    <div class="f wide" role="group" aria-label={props.label}>
      <span>{props.label}</span>
      <div class="items" ref={box}>
        <For each={items()} keyed={false}>
          {(item, i) => (
            <div class="item">
              <input
                value={item()}
                aria-label={`${props.label}: ${i + 1}`}
                onInput={(e) => props.onValue(items().map((x, j) => (j === i ? e.currentTarget.value : x)))}
                onBlur={(e) => {
                  const inside = isNode(e.relatedTarget) && e.currentTarget.parentElement?.contains(e.relatedTarget);
                  if (!e.currentTarget.value.trim() && !inside) {
                    without(i);
                  }
                }}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    add();
                  }
                }}
              />
              <button type="button" class="x" aria-label={`Убрать ${i + 1}`} title="Убрать" onClick={() => without(i)}>
                ×
              </button>
            </div>
          )}
        </For>
      </div>
      <button type="button" class="small add" onClick={add}>
        + {props.add ?? "Добавить"}
      </button>
    </div>
  );
}

type SortableListProps<T> = {
  items: ReadonlyArray<T>;
  title: (item: T) => JSX.Element;
  /** What always stands after the items. */
  last?: string | false;
  /** An added row still has to be filled in, so it opens at once. */
  openNew?: boolean;
  onChange: (items: Array<T>) => void;
  extra?: (item: Accessor<T>) => JSX.Element;
  /** The row's form, opened by a button; without it a row can only be moved and removed. */
  children?: (item: Accessor<T>, set: (next: T) => void) => JSX.Element;
};

/** An ordered list: the first is tried first. */
export function SortableList<T>(props: SortableListProps<T>): JSX.Element {
  const [open, setOpen] = createSignal(-1);
  createEffect(
    () => props.items.length,
    (now, was) => {
      if (props.openNew && was !== undefined && now > was) {
        setOpen(now - 1);
      }
    },
  );
  const move = (i: number, by: number): void => {
    const next = [...props.items];
    next.splice(i + by, 0, ...next.splice(i, 1));
    setOpen(open() === i ? i + by : -1);
    props.onChange(next);
  };
  const remove = (i: number): void => {
    setOpen(-1);
    props.onChange(props.items.filter((_, j) => j !== i));
  };
  return (
    <ol class="sortable">
      <For each={props.items} keyed={false}>
        {(item, i) => (
          <li>
            <div class="bar row">
              <span class="grow">{props.title(item())}</span>
              {props.extra?.(item)}
              <Show when={props.children}>
                <IconButton
                  label="Настроить"
                  open={open() === i}
                  d={open() === i ? "M6 15l6-6 6 6" : "M6 9l6 6 6-6"}
                  onClick={() => setOpen(open() === i ? -1 : i)}
                />
              </Show>
              <IconButton label="Выше" d="M12 19V5M6 11l6-6 6 6" disabled={i === 0} onClick={() => move(i, -1)} />
              <IconButton label="Ниже" d="M12 5v14M6 13l6 6 6-6" disabled={i >= props.items.length - 1} onClick={() => move(i, 1)} />
              <button type="button" class="x" aria-label="Убрать" title="Убрать" onClick={() => remove(i)}>
                ×
              </button>
            </div>
            <Show when={open() === i}>
              <div class="grid sub">
                {props.children?.(item, (next) => props.onChange(props.items.map((x, j) => (j === i ? next : x))))}
              </div>
            </Show>
          </li>
        )}
      </For>
      <Show when={props.last}>
        <li class="hint row">{props.last}</li>
      </Show>
    </ol>
  );
}

/** «Сохранить» for a form of «Дополнительно», shown once something is edited. */
export function SaveBar(props: { draft: Omit<Draft<object>, "value" | "set">; onSave: () => Promise<void> }): JSX.Element {
  let bar: HTMLDivElement | undefined;
  const { busy, error, run } = useAction();
  const save = (): Promise<void> =>
    run(async () => {
      say(null);
      if (bar?.closest("section")?.querySelector("[aria-invalid='true']")) {
        throw new Error("Сначала исправьте отмеченные поля.");
      }
      await props.onSave();
      props.draft.reset();
      say({ text: "Сохранено и уже действует." });
    });
  return (
    <Show when={props.draft.dirty()}>
      <div class="savebar" ref={bar} role="region" aria-label="Несохранённые правки">
        <ErrorText error={error()} />
        <span class="grow">Не сохранено</span>
        <CancelButton onClick={props.draft.reset} />
        <button type="button" class="primary" disabled={busy()} onClick={() => void save()}>
          {busy() ? "Сохраняю…" : "Сохранить"}
        </button>
      </div>
    </Show>
  );
}

type CodeAreaProps = {
  label: string;
  value: string;
  rows: number;
  error?: string;
  errorLine?: number;
  onValue: (value: string) => void;
};

/** A monospace editor with line numbers; `errorLine` is marked in the gutter. */
export function CodeArea(props: CodeAreaProps): JSX.Element {
  let gutter: HTMLPreElement | undefined;
  let layer: HTMLPreElement | undefined;
  return (
    <div class="f wide">
      <span>{props.label}</span>
      <div class="code">
        <pre class="gutter" ref={gutter} aria-hidden="true">
          <For each={props.value.split("\n").map((_, i) => i + 1)}>{(n) => <span class={{ bad: n === props.errorLine }}>{n}</span>}</For>
        </pre>
        <div class="ed">
          <pre class="hl" ref={layer} aria-hidden="true" innerHTML={highlight(props.value)} />
          <textarea
            aria-label={props.label}
            spellcheck={false}
            wrap="off"
            rows={props.rows}
            value={props.value}
            onInput={(e) => props.onValue(e.currentTarget.value)}
            onScroll={(e) => {
              const { scrollTop, scrollLeft } = e.currentTarget;
              gutter?.scrollTo(0, scrollTop);
              layer?.scrollTo(scrollLeft, scrollTop);
            }}
          />
        </div>
      </div>
      <Show when={props.error}>
        <em class="bad">{props.error}</em>
      </Show>
    </div>
  );
}
