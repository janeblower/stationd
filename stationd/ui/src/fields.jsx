import { createSignal, For, Show } from "solid-js";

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
        onInput={(e) => props.onValue(e.currentTarget.value)}
      />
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
    <label class="check">
      <input
        type="checkbox"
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
