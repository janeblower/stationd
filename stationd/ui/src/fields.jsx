import { createSignal, For, Show, snapshot } from "solid-js";

/** A long explanation, folded behind «Подробнее» so the form stays short. */
export function More(props) {
  return (
    <details class={["more", props.class]}>
      <summary>{props.label ?? "Подробнее"}</summary>
      <div class="hint">{props.children}</div>
    </details>
  );
}

export function Text(props) {
  return (
    <label class={["f", props.class]}>
      <span>{props.label}</span>
      <input
        type={props.type ?? "text"}
        value={props.value ?? ""}
        placeholder={props.placeholder ?? ""}
        readOnly={props.readOnly}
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

// Empty means "not set": the server then applies its default.
export function Num(props) {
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

export function Area(props) {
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

/** One item per line, taken when the field loses focus; an empty list means "not set". */
export function Lines(props) {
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
        const items = v.split("\n").map((s) => s.trim()).filter(Boolean);
        props.onValue(items.length ? items : undefined);
      }}
    />
  );
}

/** "name = value" per line, taken when the field loses focus; an empty map means "not set". */
export function Pairs(props) {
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
        const pairs = v
          .split("\n")
          .filter((l) => l.trim())
          .map((l) => {
            const at = l.indexOf("=");
            return at < 0 ? [l.trim(), ""] : [l.slice(0, at).trim(), l.slice(at + 1).trim()];
          });
        const bad = pairs.find(([name, value]) => !name || !value);
        setError(bad ? `Нужно «${props.what ?? "название = адрес"}»: ${bad.join(" = ")}` : "");
        if (!bad) props.onValue(pairs.length ? Object.fromEntries(pairs) : undefined);
      }}
    />
  );
}

/** JSON text, taken when the field loses focus and parses; empty means "not set". */
export function Json(props) {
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
          return props.onValue(undefined);
        }
        try {
          props.onValue(JSON.parse(v));
          setError("");
        } catch (e) {
          setError(`Не JSON: ${e.message}`);
        }
      }}
    />
  );
}

export function Check(props) {
  return (
    <label class={["check", props.class]}>
      <input
        type="checkbox"
        role="switch"
        checked={!!props.value}
        disabled={props.disabled}
        onChange={(e) => props.onValue(e.currentTarget.checked)}
      />
      <span>{props.label}</span>
    </label>
  );
}

export function Pick(props) {
  return (
    <label class={["f", props.class]}>
      <span>{props.label}</span>
      <select onChange={(e) => props.onValue(e.currentTarget.value)}>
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

/** Short texts, one field each, such as example phrases; an empty list means "not set". */
export function ListEditor(props) {
  let box;
  const items = () => props.value ?? [];
  const write = (next) => props.onValue(next.length ? next : undefined);
  const add = () => {
    write([...items(), ""]);
    queueMicrotask(() => requestAnimationFrame(() => [...box.querySelectorAll("input")].at(-1)?.focus()));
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
                onBlur={(e) =>
                  !e.currentTarget.value.trim() &&
                  !e.currentTarget.parentElement.contains(e.relatedTarget) &&
                  write(items().filter((_, j) => j !== i))
                }
                onKeyDown={(e) => e.key === "Enter" && (e.preventDefault(), add())}
              />
              <button type="button" class="x" aria-label={`Убрать ${i + 1}`} title="Убрать" onClick={() => write(items().filter((_, j) => j !== i))}>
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

const PARAM_TYPES = { string: "строка", integer: "целое", number: "число", boolean: "да/нет" };
const plain = (v) => (v === undefined ? undefined : structuredClone(snapshot(v)));

/** Tool parameters as rows; other keys of a parameter's schema (enum, format…) are kept. */
export function ParamsEditor(props) {
  const toRows = (s) => Object.entries(s?.properties ?? {}).map(([name, p]) => ({ name, p, req: (s.required ?? []).includes(name) }));
  const [rows, setRows] = createSignal(toRows(plain(props.value)));
  const problem = () => {
    const names = rows().map((r) => r.name.trim()).filter(Boolean);
    const bad = names.find((n) => !/^[A-Za-z_][A-Za-z0-9_]*$/.test(n));
    if (bad) return `Имя «${bad}»: латиница, цифры и _, не с цифры.`;
    const dup = names.find((n, i) => names.indexOf(n) !== i);
    return dup ? `Параметр «${dup}» повторяется.` : "";
  };
  const update = (next) => {
    setRows(next);
    const named = next.filter((r) => r.name.trim());
    const schema = { ...plain(props.value), type: "object", properties: Object.fromEntries(named.map((r) => [r.name.trim(), r.p])) };
    const req = named.filter((r) => r.req).map((r) => r.name.trim());
    if (req.length) schema.required = req;
    else delete schema.required;
    props.onValue(schema);
  };
  const change = (i, patch) => update(rows().map((r, j) => (j === i ? { ...r, ...patch } : r)));
  const setProp = (i, k, v) => {
    const p = { ...rows()[i].p };
    if (v === "" || v === undefined) delete p[k];
    else p[k] = v;
    change(i, { p });
  };
  return (
    <div class={["f", "wide", props.class]} role="group" aria-label={props.label ?? "Параметры"}>
      <span>{props.label ?? "Параметры"}</span>
      <div class="items">
        <For each={rows()} keyed={false} fallback={<p class="hint">Без параметров.</p>}>
          {(r, i) => (
            <div class="prow">
              <input value={r().name} placeholder="имя" aria-label={`Имя параметра ${i + 1}`} onInput={(e) => change(i, { name: e.currentTarget.value })} />
              <select aria-label={`Тип параметра ${i + 1}`} onChange={(e) => setProp(i, "type", e.currentTarget.value)}>
                <For each={[...new Set([...Object.keys(PARAM_TYPES), r().p.type ?? "string"])]}>
                  {(t) => (
                    <option value={t} selected={(r().p.type ?? "string") === t}>
                      {PARAM_TYPES[t] ?? t}
                    </option>
                  )}
                </For>
              </select>
              <label class="req">
                <input type="checkbox" checked={r().req} onChange={(e) => change(i, { req: e.currentTarget.checked })} />
                обязательный
              </label>
              <button type="button" class="x" aria-label={`Убрать параметр ${i + 1}`} title="Убрать" onClick={() => update(rows().filter((_, j) => j !== i))}>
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
