import type { JSX } from "@solidjs/web";
import type { Accessor } from "solid-js";
import { createSignal, For, Show } from "solid-js";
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

type MoreProps = {
  class?: string;
  label?: string;
  children: JSX.Element;
};

/** What few need, folded so the page stays short. */
export function More(props: MoreProps): JSX.Element {
  return (
    <details class={["more", props.class]}>
      <summary>{props.label ?? "Подробнее"}</summary>
      <div class="more-body">{props.children}</div>
    </details>
  );
}

type TextProps = {
  class?: string;
  label: string;
  type?: string;
  value?: string;
  placeholder?: string;
  help?: JSX.Element;
  error?: string | false;
  onValue: (value: string) => void;
};

export function Text(props: TextProps): JSX.Element {
  return (
    <label class={["f", props.class]}>
      <span>{props.label}</span>
      <input
        type={props.type ?? "text"}
        value={props.value ?? ""}
        placeholder={props.placeholder ?? ""}
        autocomplete={props.type === "password" ? "new-password" : "off"}
        aria-invalid={props.error ? "true" : undefined}
        onInput={(e) => props.onValue(e.currentTarget.value)}
      />
      <Show when={props.error} fallback={props.help && <small class="hint">{props.help}</small>}>
        <em class="bad">{props.error}</em>
      </Show>
    </label>
  );
}

type NumProps = {
  class?: string;
  label: string;
  value?: number;
  placeholder?: string;
  min?: number;
  max?: number;
  onValue: (value: number | undefined) => void;
};

// Empty means "not set": the server then applies its default.
export function Num(props: NumProps): JSX.Element {
  return (
    <label class={["f", "num", props.class]}>
      <span>{props.label}</span>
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
    </label>
  );
}

type AreaProps = {
  class?: string;
  label: string;
  mono?: boolean;
  rows?: number;
  value?: string;
  placeholder?: string;
  error?: string | false;
  onValue: (value: string) => void;
};

export function Area(props: AreaProps): JSX.Element {
  return (
    <label class={["f", "wide", props.class]}>
      <span>{props.label}</span>
      <textarea
        class={{ mono: props.mono }}
        rows={props.rows ?? 3}
        value={props.value ?? ""}
        placeholder={props.placeholder ?? ""}
        aria-invalid={props.error ? "true" : undefined}
        onInput={(e) => props.onValue(e.currentTarget.value)}
      />
      <Show when={props.error}>
        <em class="bad">{props.error}</em>
      </Show>
    </label>
  );
}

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

type JsonFieldProps = {
  label: string;
  rows?: number;
  placeholder?: string;
  value: JsonObject | undefined;
  onValue: (value: JsonObject | undefined) => void;
};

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

type PairsProps = {
  label: string;
  value: Record<string, string> | undefined;
  onValue: (value: Record<string, string> | undefined) => void;
};

const parsePairs = (text: string): Record<string, string> | undefined => {
  const pairs = text.split("\n").flatMap((line): Array<[string, string]> => {
    if (!line.trim()) {
      return [];
    }
    const at = line.indexOf("=");
    const name = line.slice(0, Math.max(0, at)).trim();
    const value = line.slice(at + 1).trim();
    if (!name || !value) {
      throw new Error(`Нужно «название = значение»: ${line.trim()}`);
    }
    return [[name, value]];
  });
  return pairs.length > 0 ? Object.fromEntries(pairs) : undefined;
};

/** "name = value" per line. */
export const Pairs = (props: PairsProps): JSX.Element => (
  <Parsed<Record<string, string>>
    {...props}
    placeholder="название = значение"
    format={(v) =>
      Object.entries(v ?? {})
        .map(([k, x]) => `${k} = ${x}`)
        .join("\n")
    }
    parse={parsePairs}
  />
);

type CheckProps = {
  class?: string;
  label: string;
  value?: boolean;
  disabled?: boolean;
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
        disabled={props.disabled}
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

type PickProps<T extends string = string> = {
  class?: string;
  label: string;
  options: ReadonlyArray<T>;
  labels?: Partial<Record<T, string>>;
  empty?: string;
  value?: T | "";
  onValue: (value: T) => void;
};

export function Pick<T extends string = string>(props: PickProps<T>): JSX.Element {
  return (
    <label class={["f", props.class]}>
      <span>{props.label}</span>
      <select
        onChange={(e) => {
          const val = e.currentTarget.value;
          const matched = props.options.find((o) => o === val);
          if (matched !== undefined) {
            props.onValue(matched);
          } else if (val === "") {
            // oxlint-disable-next-line typescript/no-unsafe-type-assertion
            props.onValue("" as T);
          }
        }}
      >
        <Show when={props.empty}>
          <option value="" selected={!props.value}>
            {props.empty}
          </option>
        </Show>
        <For each={props.options}>
          {(o) => (
            <option value={o} selected={o === props.value}>
              {props.labels?.[o] ?? o}
            </option>
          )}
        </For>
      </select>
    </label>
  );
}

type ListEditorProps = {
  class?: string;
  label: string;
  placeholder?: string;
  add?: string;
  value?: Array<string>;
  onValue: (value: Array<string> | undefined) => void;
};

function isNode(target: EventTarget | null): target is Node {
  return target !== null && "nodeType" in target;
}

/** Short texts, one field each, such as example phrases; an empty list means "not set". */
export function ListEditor(props: ListEditorProps): JSX.Element {
  let box: HTMLDivElement | undefined;
  const items = (): Array<string> => props.value ?? [];
  const write = (next: Array<string>): void => props.onValue(next.length > 0 ? next : undefined);
  const add = (): void => {
    write([...items(), ""]);
    queueMicrotask(() =>
      requestAnimationFrame(() => {
        if (!box) {
          return;
        }
        [...box.querySelectorAll("input")].at(-1)?.focus();
      }),
    );
  };
  return (
    <div class={["f", "wide", props.class]} role="group" aria-label={props.label}>
      <span>{props.label}</span>
      <div class="items" ref={box}>
        <For each={items()} keyed={false}>
          {(item, i) => (
            <div class="item">
              <input
                value={item()}
                placeholder={props.placeholder ?? ""}
                aria-label={`${props.label}: ${i + 1}`}
                onInput={(e) => write(items().map((x, j) => (j === i ? e.currentTarget.value : x)))}
                onBlur={(e) => {
                  const parent = e.currentTarget.parentElement;
                  const inside = isNode(e.relatedTarget) && parent !== null && parent.contains(e.relatedTarget);
                  if (!e.currentTarget.value.trim() && !inside) {
                    write(items().filter((_, j) => j !== i));
                  }
                }}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    add();
                  }
                }}
              />
              <button
                type="button"
                class="x"
                aria-label={`Убрать ${i + 1}`}
                title="Убрать"
                onClick={() => write(items().filter((_, j) => j !== i))}
              >
                ×
              </button>
            </div>
          )}
        </For>
      </div>
      <button type="button" class="small add-item" onClick={add}>
        + {props.add ?? "Добавить"}
      </button>
    </div>
  );
}

type SortableListProps<T> = {
  items: ReadonlyArray<T>;
  title: (item: T) => JSX.Element;
  empty?: string;
  onChange: (items: Array<T>) => void;
  extra?: (item: Accessor<T>) => JSX.Element;
  /** The row's form, opened by a button; without it a row can only be moved and removed. */
  children?: (item: Accessor<T>, set: (next: T) => void) => JSX.Element;
};

/** An ordered list: the first is tried first. */
export function SortableList<T>(props: SortableListProps<T>): JSX.Element {
  const [open, setOpen] = createSignal(-1);
  const move = (i: number, by: number): void => {
    const next = [...props.items];
    next.splice(i + by, 0, ...next.splice(i, 1));
    props.onChange(next);
    if (open() === i) {
      setOpen(i + by);
    }
  };
  return (
    <ol class="sortable">
      <For each={props.items} keyed={false} fallback={props.empty && <li class="hint">{props.empty}</li>}>
        {(item, i) => (
          <li>
            <div class="bar row">
              <span class="grow">{props.title(item())}</span>
              {props.extra?.(item)}
              <Show when={props.children}>
                <button
                  type="button"
                  class="ghost icon-btn"
                  aria-expanded={open() === i ? "true" : "false"}
                  aria-label="Настроить"
                  title="Настроить"
                  onClick={() => setOpen(open() === i ? -1 : i)}
                >
                  <Ico d={open() === i ? "M6 15l6-6 6 6" : "M6 9l6 6 6-6"} />
                </button>
              </Show>
              <button type="button" class="ghost icon-btn" aria-label="Выше" title="Выше" disabled={i === 0} onClick={() => move(i, -1)}>
                <Ico d="M12 19V5M6 11l6-6 6 6" />
              </button>
              <button
                type="button"
                class="ghost icon-btn"
                aria-label="Ниже"
                title="Ниже"
                disabled={i >= props.items.length - 1}
                onClick={() => move(i, 1)}
              >
                <Ico d="M12 5v14M6 13l6 6 6-6" />
              </button>
              <button
                type="button"
                class="x"
                aria-label="Убрать"
                title="Убрать"
                onClick={() => {
                  setOpen(-1);
                  props.onChange(props.items.filter((_, j) => j !== i));
                }}
              >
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
    </ol>
  );
}

/** «Сохранить» for a form of «Дополнительно», shown once something is edited. */
export function SaveBar(props: { draft: Omit<Draft<object>, "value" | "set">; onSave: () => Promise<void> }): JSX.Element {
  let bar: HTMLDivElement | undefined;
  const { busy, error, setError, run } = useAction();
  const save = (): void => {
    if (bar?.closest("section")?.querySelector("[aria-invalid='true']")) {
      setError("Сначала исправьте отмеченные поля.");
      return;
    }
    void run(async () => {
      await props.onSave();
      props.draft.reset();
      say({ text: "Сохранено и уже действует." });
    });
  };
  return (
    <Show when={props.draft.dirty()}>
      <div class="savebar" ref={bar} role="region" aria-label="Несохранённые правки">
        <div class="grow">{error() ? <ErrorText error={error()} /> : "Есть несохранённые правки"}</div>
        <CancelButton onClick={props.draft.reset} />
        <button type="button" class="primary" disabled={busy()} onClick={save}>
          {busy() ? "Сохраняю…" : "Сохранить"}
        </button>
      </div>
    </Show>
  );
}

type CodeAreaProps = {
  label: string;
  value?: string;
  readOnly?: boolean;
  rows?: number;
  error?: string;
  errorLine?: number;
  onValue?: (value: string) => void;
};

/** A monospace editor with line numbers; `errorLine` is marked in the gutter. */
export function CodeArea(props: CodeAreaProps): JSX.Element {
  let gutter: HTMLPreElement | undefined;
  let layer: HTMLPreElement | undefined;
  const numbers = (): Array<number> => Array.from({ length: Math.max(1, (props.value ?? "").split("\n").length) }, (_, i) => i + 1);
  return (
    <div class="f wide">
      <span>{props.label}</span>
      <div class={["code", { ro: props.readOnly }]}>
        <pre class="gutter" ref={gutter} aria-hidden="true">
          <For each={numbers()}>{(n) => <span class={{ bad: n === props.errorLine }}>{n}</span>}</For>
        </pre>
        <div class="ed">
          <pre class="hl" ref={layer} aria-hidden="true" innerHTML={highlight(props.value ?? "")} />
          <textarea
            aria-label={props.label}
            spellcheck={false}
            wrap="off"
            rows={props.rows ?? 14}
            value={props.value ?? ""}
            readonly={props.readOnly}
            onInput={(e) => props.onValue?.(e.currentTarget.value)}
            onScroll={(e) => {
              if (gutter) {
                gutter.scrollTop = e.currentTarget.scrollTop;
              }
              if (layer) {
                layer.scrollTop = e.currentTarget.scrollTop;
                layer.scrollLeft = e.currentTarget.scrollLeft;
              }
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
