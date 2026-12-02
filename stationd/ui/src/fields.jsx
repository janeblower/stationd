import { For, Show } from "solid-js";

export function Text(props) {
  return (
    <label class={["f", props.class]}>
      <span>{props.label}</span>
      <input
        type={props.type ?? "text"}
        value={props.value ?? ""}
        placeholder={props.placeholder ?? ""}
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

export function Check(props) {
  return (
    <label class="check">
      <input
        type="checkbox"
        checked={!!props.value}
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

/** Controls of one fallback route: move it in the chain or drop it. */
export function RouteBar(props) {
  return (
    <div class="bar">
      <b>{props.title}</b>
      <span class="grow" />
      {props.children}
      <button class="icon" title="Выше" disabled={props.index === 0} onClick={() => props.onMove(-1)}>
        ↑
      </button>
      <button
        class="icon"
        title="Ниже"
        disabled={props.index === props.count - 1}
        onClick={() => props.onMove(1)}
      >
        ↓
      </button>
      <button class="icon danger" title="Удалить" onClick={props.onRemove}>
        ✕
      </button>
    </div>
  );
}

export function moveItem(list, i, delta) {
  const j = i + delta;
  if (j < 0 || j >= list.length) return;
  const [item] = list.splice(i, 1);
  list.splice(j, 0, item);
}

export function put(obj, key, value) {
  if (value === undefined || value === "") delete obj[key];
  else obj[key] = value;
}
