import type { JSX } from "@solidjs/web";
import { createSignal, For, Show, snapshot } from "solid-js";
import { errorMessage, parseJson } from "./api.ts";
import type { JsonSchemaObject, JsonSchemaProperty, JsonValue } from "./types.ts";

type MoreProps = {
  class?: string;
  label?: string;
  children: JSX.Element;
};

/** A long explanation, folded behind «Подробнее» so the form stays short. */
export function More(props: MoreProps): JSX.Element {
  return (
    <details class={["more", props.class]}>
      <summary>{props.label ?? "Подробнее"}</summary>
      <div class="hint">{props.children}</div>
    </details>
  );
}

type TextProps = {
  class?: string;
  label: string;
  type?: string;
  value?: string;
  placeholder?: string;
  readOnly?: boolean;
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
        readonly={props.readOnly}
        autocomplete="off"
        aria-invalid={props.error ? "true" : undefined}
        onInput={(e) => props.onValue(e.currentTarget.value)}
      />
      <Show when={props.error}>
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
  onValue: (value: number | undefined) => void;
};

// Empty means "not set": the server then applies its default.
export function Num(props: NumProps): JSX.Element {
  return (
    <label class={["f", "num", props.class]}>
      <span>{props.label}</span>
      <input
        type="number"
        step="any"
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
  onCommit?: (value: string) => void;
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
        onInput={(e) => props.onValue(e.currentTarget.value)}
        onChange={(e) => props.onCommit?.(e.currentTarget.value)}
      />
      <Show when={props.error}>
        <em class="bad">{props.error}</em>
      </Show>
    </label>
  );
}

type LinesProps = {
  class?: string;
  label: string;
  rows?: number;
  placeholder?: string;
  value?: Array<string>;
  onValue: (value: Array<string> | undefined) => void;
};

/** One item per line, taken when the field loses focus; an empty list means "not set". */
export function Lines(props: LinesProps): JSX.Element {
  const [text, setText] = createSignal(() => (props.value ?? []).join("\n"));
  return (
    <Area
      mono
      class={props.class}
      label={props.label}
      rows={props.rows ?? 4}
      placeholder={props.placeholder}
      value={text()}
      onValue={setText}
      onCommit={(v) => {
        const items = v.split("\n").flatMap((s) => {
          const trimmed = s.trim();
          return trimmed ? [trimmed] : [];
        });
        props.onValue(items.length > 0 ? items : undefined);
      }}
    />
  );
}

type PairsProps = {
  class?: string;
  label: string;
  rows?: number;
  placeholder?: string;
  what?: string;
  value?: Record<string, string>;
  onValue: (value: Record<string, string> | undefined) => void;
};

/** "name = value" per line, taken when the field loses focus; an empty map means "not set". */
export function Pairs(props: PairsProps): JSX.Element {
  const [text, setText] = createSignal(() =>
    Object.entries(props.value ?? {})
      .map(([k, v]) => `${k} = ${v}`)
      .join("\n"),
  );
  const [error, setError] = createSignal("");
  return (
    <Area
      mono
      class={props.class}
      label={props.label}
      rows={props.rows ?? 4}
      placeholder={props.placeholder}
      value={text()}
      error={error()}
      onValue={setText}
      onCommit={(v) => {
        const pairs = v.split("\n").flatMap((l): Array<readonly [string, string]> => {
          if (!l.trim()) {
            return [];
          }
          const at = l.indexOf("=");
          return [at < 0 ? [l.trim(), ""] : [l.slice(0, at).trim(), l.slice(at + 1).trim()]];
        });
        const bad = pairs.find(([name, value]) => !name || !value);
        setError(bad ? `Нужно «${props.what ?? "название = адрес"}»: ${bad.join(" = ")}` : "");
        if (!bad) {
          props.onValue(pairs.length > 0 ? Object.fromEntries(pairs) : undefined);
        }
      }}
    />
  );
}

type JsonProps = {
  class?: string;
  label: string;
  rows?: number;
  placeholder?: string;
  value?: JsonValue;
  onValue: (value: JsonValue | undefined) => void;
};

/** JSON text, taken when the field loses focus and parses; empty means "not set". */
export function Json(props: JsonProps): JSX.Element {
  const [text, setText] = createSignal(() => (props.value === undefined ? "" : JSON.stringify(props.value, null, 2)));
  const [error, setError] = createSignal("");
  return (
    <Area
      mono
      class={props.class}
      label={props.label}
      rows={props.rows ?? 6}
      placeholder={props.placeholder}
      value={text()}
      error={error()}
      onValue={setText}
      onCommit={(v) => {
        if (!v.trim()) {
          setError("");
          props.onValue(undefined);
          return;
        }
        try {
          props.onValue(parseJson<JsonValue>(v));
          setError("");
        } catch (error) {
          setError(`Не JSON: ${errorMessage(error)}`);
        }
      }}
    />
  );
}

type CheckProps = {
  class?: string;
  label: string;
  value?: boolean;
  disabled?: boolean;
  onValue: (value: boolean) => void;
};

export function Check(props: CheckProps): JSX.Element {
  return (
    <label class={["check", props.class]}>
      <input
        type="checkbox"
        role="switch"
        checked={Boolean(props.value)}
        disabled={props.disabled}
        onChange={(e) => props.onValue(e.currentTarget.checked)}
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

const PARAM_TYPES: Record<string, string> = { string: "строка", integer: "целое", number: "число", boolean: "да/нет" };

function plain<T>(v: T | undefined): T | undefined {
  return v === undefined ? undefined : structuredClone(snapshot(v));
}

type ParamRow = {
  name: string;
  p: JsonSchemaProperty;
  req: boolean;
};

type ParamsEditorProps = {
  class?: string;
  label?: string;
  value?: JsonSchemaObject;
  onValue: (value: JsonSchemaObject) => void;
};

function toParamRows(s: JsonSchemaObject | undefined): Array<ParamRow> {
  return Object.entries(s?.properties ?? {}).map(([name, p]) => ({ name, p, req: (s?.required ?? []).includes(name) }));
}

/** Tool parameters as rows; other keys of a parameter's schema (enum, format…) are kept. */
export function ParamsEditor(props: ParamsEditorProps): JSX.Element {
  const [rows, setRows] = createSignal<Array<ParamRow>>(toParamRows(plain(props.value)));
  const problem = (): string => {
    const names = rows().flatMap((r) => {
      const trimmed = r.name.trim();
      return trimmed ? [trimmed] : [];
    });
    const bad = names.find((n) => !/^[A-Za-z_][A-Za-z0-9_]*$/.test(n));
    if (bad) {
      return `Имя «${bad}»: латиница, цифры и _, не с цифры.`;
    }
    const dup = names.find((n, i) => names.indexOf(n) !== i);
    return dup ? `Параметр «${dup}» повторяется.` : "";
  };
  const update = (next: Array<ParamRow>): void => {
    setRows(next);
    const named = next.filter((r) => Boolean(r.name.trim()));
    const schema: JsonSchemaObject = {
      ...plain(props.value),
      type: "object",
      properties: Object.fromEntries(named.map((r) => [r.name.trim(), r.p])),
    };
    const req = named.flatMap((r) => (r.req ? [r.name.trim()] : []));
    if (req.length > 0) {
      schema.required = req;
    } else {
      delete schema.required;
    }
    props.onValue(schema);
  };
  const change = (i: number, patch: Partial<ParamRow>): void => update(rows().map((r, j) => (j === i ? { ...r, ...patch } : r)));
  const setProp = (i: number, k: "type" | "description", v: string | undefined): void => {
    const row = rows()[i];
    if (!row) {
      return;
    }
    const p: JsonSchemaProperty = { ...row.p };
    if (v === "" || v === undefined) {
      delete p[k];
    } else {
      p[k] = v;
    }
    change(i, { p });
  };
  return (
    <div class={["f", "wide", props.class]} role="group" aria-label={props.label ?? "Параметры"}>
      <span>{props.label ?? "Параметры"}</span>
      <div class="items">
        <For each={rows()} keyed={false} fallback={<p class="hint">Без параметров.</p>}>
          {(r, i) => (
            <div class="prow">
              <input
                value={r().name}
                placeholder="имя"
                aria-label={`Имя параметра ${i + 1}`}
                onInput={(e) => change(i, { name: e.currentTarget.value })}
              />
              <select aria-label={`Тип параметра ${i + 1}`} onChange={(e) => setProp(i, "type", e.currentTarget.value)}>
                <For each={[...new Set([...Object.keys(PARAM_TYPES), String(r().p.type ?? "string")])]}>
                  {(t) => (
                    <option value={t} selected={String(r().p.type ?? "string") === t}>
                      {PARAM_TYPES[t] ?? t}
                    </option>
                  )}
                </For>
              </select>
              <label class="req">
                <input type="checkbox" checked={r().req} onChange={(e) => change(i, { req: e.currentTarget.checked })} />
                обязательный
              </label>
              <button
                type="button"
                class="x"
                aria-label={`Убрать параметр ${i + 1}`}
                title="Убрать"
                onClick={() => update(rows().filter((_, j) => j !== i))}
              >
                ×
              </button>
              <input
                class="d"
                value={r().p.description ?? ""}
                placeholder="описание для модели"
                aria-label={`Описание параметра ${i + 1}`}
                onInput={(e) => setProp(i, "description", e.currentTarget.value)}
              />
            </div>
          )}
        </For>
      </div>
      <Show when={problem()}>
        <em class="bad">{problem()}</em>
      </Show>
      <button type="button" class="small add-item" onClick={() => update([...rows(), { name: "", p: { type: "string" }, req: false }])}>
        + Параметр
      </button>
    </div>
  );
}
