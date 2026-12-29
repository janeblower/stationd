import type { JSX } from "@solidjs/web";
import { createEffect, createSignal, createUniqueId, For, onSettled, Show } from "solid-js";
import { apiJson, errorBody, errorMessage } from "./api.ts";
import type { ListStage, Model } from "./types.ts";

export type ComboItem = { value: string; title: string; hint?: string };

type ComboProps = {
  class?: string;
  label: string;
  value: string;
  /** What to show for a value that is not in `items` yet. */
  shown?: string;
  placeholder?: string;
  items?: ReadonlyArray<ComboItem>;
  /** Asked instead of `items`, with what is typed. */
  search?: (query: string) => Promise<ReadonlyArray<ComboItem>>;
  loading?: boolean;
  /** The typed text itself may be the value. */
  free?: boolean;
  help?: JSX.Element;
  error?: string | false;
  onOpen?: () => void;
  onValue: (value: string) => void;
};

// More rows than this only slow the page down: typing narrows the list faster than scrolling.
const MAX_ROWS = 100;
const SEARCH_PAUSE_MS = 250;

const folded = (s: string): string => s.toLowerCase().replaceAll("ё", "е");

/** A dropdown filtered by typing. The list lives in the top layer, so a dialog does not cut it. */
export function Combo(props: ComboProps): JSX.Element {
  const id = createUniqueId();
  let input: HTMLInputElement | undefined;
  let list: HTMLDivElement | undefined;
  const [open, setOpen] = createSignal(false);
  // What is typed; null shows the chosen item.
  const [query, setQuery] = createSignal<string | null>(null);
  const [active, setActive] = createSignal(0);
  const [found, setFound] = createSignal<ReadonlyArray<ComboItem>>([]);
  const [searching, setSearching] = createSignal(false);
  const [failed, setFailed] = createSignal("");
  let timer: ReturnType<typeof setTimeout> | undefined;
  let asked = 0;

  const all = (): ReadonlyArray<ComboItem> => (props.search ? found() : (props.items ?? []));
  const rows = (): Array<ComboItem> => {
    const words = props.search ? [] : folded(query() ?? "").split(/\s+/);
    const fits = all().filter((x) => {
      const text = folded(`${x.title} ${x.value} ${x.hint ?? ""}`);
      return words.every((w) => text.includes(w));
    });
    const typed = query()?.trim();
    const own = props.free && typed && !all().some((x) => x.value === typed) ? [{ value: typed, title: typed, hint: "как написано" }] : [];
    return [...fits.slice(0, MAX_ROWS), ...own];
  };
  const title = (): string => (props.value ? (all().find((x) => x.value === props.value)?.title ?? props.shown ?? props.value) : "");

  const ask = (text: string, pause: number): void => {
    clearTimeout(timer);
    timer = setTimeout(() => {
      const mine = ++asked;
      setSearching(true);
      void props
        .search?.(text)
        .then(
          (items) => {
            if (mine === asked) {
              setFound(items);
              setFailed("");
            }
          },
          (error: unknown) => {
            if (mine === asked) {
              setFailed(errorMessage(error));
            }
          },
        )
        .finally(() => setSearching(false));
    }, pause);
  };
  const place = (): void => {
    if (!input || !list) {
      return;
    }
    const r = input.getBoundingClientRect();
    const height = visualViewport?.height ?? innerHeight;
    const below = height - r.bottom - 12;
    const above = r.top - 12;
    const up = below < 220 && above > below;
    Object.assign(list.style, {
      left: `${r.left}px`,
      width: `${r.width}px`,
      maxHeight: `${Math.min(320, up ? above : below)}px`,
      top: up ? "auto" : `${r.bottom + 4}px`,
      bottom: up ? `${innerHeight - r.top + 4}px` : "auto",
    });
  };
  const show = (): void => {
    if (open()) {
      return;
    }
    props.onOpen?.();
    if (props.search) {
      ask("", 0);
    }
    setActive(Math.max(0, props.search ? 0 : all().findIndex((x) => x.value === props.value)));
    setOpen(true);
  };
  const close = (): void => {
    setOpen(false);
    setQuery(null);
  };
  const choose = (item: ComboItem | undefined): void => {
    if (item) {
      props.onValue(item.value);
    }
    close();
  };
  onSettled(() => {
    addEventListener("scroll", place, true);
    addEventListener("resize", place);
    return () => {
      clearTimeout(timer);
      removeEventListener("scroll", place, true);
      removeEventListener("resize", place);
    };
  });
  createEffect(open, (now) => {
    if (now) {
      place();
      list?.showPopover();
    } else if (list?.matches(":popover-open")) {
      list.hidePopover();
    }
  });
  createEffect(
    () => open() && rows()[active()] && active(),
    (i) => {
      if (typeof i === "number") {
        document.getElementById(`${id}-${i}`)?.scrollIntoView({ block: "nearest" });
      }
    },
  );

  const onKeyDown = (e: KeyboardEvent): void => {
    const n = rows().length;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      if (open()) {
        setActive((i) => (n > 0 ? (i + (e.key === "ArrowDown" ? 1 : n - 1)) % n : 0));
      } else {
        show();
      }
    } else if (e.key === "Enter" && open()) {
      e.preventDefault();
      choose(rows()[active()]);
    } else if (e.key === "Escape" && open()) {
      // The dialog around must not close with the list.
      e.preventDefault();
      e.stopPropagation();
      close();
    }
  };
  // Text left in a free field is its value; elsewhere it was only a filter.
  const onBlur = (): void => {
    const typed = query()?.trim();
    if (props.free && open() && typed) {
      props.onValue(all().find((x) => folded(x.title) === folded(typed))?.value ?? typed);
    }
    close();
  };

  return (
    <div class={["f combo", props.class]}>
      <label for={`${id}-in`}>{props.label}</label>
      <input
        id={`${id}-in`}
        ref={input}
        role="combobox"
        aria-expanded={open() ? "true" : "false"}
        aria-controls={id}
        aria-autocomplete="list"
        aria-activedescendant={open() && rows().length > 0 ? `${id}-${active()}` : undefined}
        aria-invalid={props.error ? "true" : undefined}
        autocomplete="off"
        spellcheck={false}
        placeholder={props.loading ? "Загружаю список…" : (props.placeholder ?? "Начните вводить")}
        value={query() ?? title()}
        onFocus={(e) => e.currentTarget.select()}
        onClick={show}
        onInput={(e) => {
          const text = e.currentTarget.value;
          show();
          setQuery(text);
          setActive(0);
          if (props.search) {
            ask(text, SEARCH_PAUSE_MS);
          }
        }}
        onKeyDown={onKeyDown}
        onBlur={onBlur}
      />
      <Show when={props.error} fallback={props.help && <small class="hint">{props.help}</small>}>
        <em class="bad">{props.error}</em>
      </Show>
      <div
        id={id}
        ref={list}
        class="options"
        role="listbox"
        aria-label={props.label}
        popover="manual"
        onPointerDown={(e) => e.preventDefault()}
      >
        <For
          each={rows()}
          keyed={false}
          fallback={<p class="hint">{failed() || (props.loading || searching() ? "Загружаю…" : "Ничего не найдено")}</p>}
        >
          {(item, i) => (
            <div
              id={`${id}-${i}`}
              role="option"
              class={{ active: active() === i }}
              aria-selected={item().value === props.value ? "true" : "false"}
              onClick={() => choose(item())}
            >
              <span class="grow">{item().title}</span>
              <Show when={item().hint}>
                <span class="hint">{item().hint}</span>
              </Show>
            </div>
          )}
        </For>
        <Show when={!props.search && all().length > MAX_ROWS && rows().length >= MAX_ROWS}>
          <p class="hint">Показаны первые {MAX_ROWS}. Введите часть названия.</p>
        </Show>
      </div>
    </div>
  );
}

/** Where a model list comes from: a saved service, or one being added. */
export type ModelSource = { provider?: string; preset?: string; url?: string; key?: string; stage: ListStage };
export type ModelList = {
  items: () => Array<Model>;
  loading: () => boolean;
  error: () => string;
  field: () => string;
  load: () => Promise<void>;
};

/** The models of a service. `load` asks again only if the source changed since the last answer. */
export function createModelList(source: () => ModelSource): ModelList {
  const [items, setItems] = createSignal<Array<Model>>([]);
  const [loading, setLoading] = createSignal(false);
  const [error, setError] = createSignal("");
  const [field, setField] = createSignal("");
  let have = "";
  const load = async (): Promise<void> => {
    const from = source();
    const key = JSON.stringify(from);
    if (key === have) {
      return;
    }
    have = key;
    setLoading(true);
    setError("");
    setField("");
    try {
      const { models } = await apiJson<{ models: Array<Model> }>("/api/models/list", from);
      if (key === have) {
        setItems(models);
      }
    } catch (error) {
      if (key === have) {
        have = "";
        setItems([]);
        setError(errorMessage(error));
        setField(errorBody(error).field ?? "");
      }
    } finally {
      setLoading(false);
    }
  };
  return { items, loading, error, field, load };
}

type ModelComboProps = { class?: string; label?: string; list: ModelList; value: string; onValue: (model: Model) => void };

const bare = (id: string): Model => ({
  id,
  name: id,
  context: null,
  price_in: null,
  price_out: null,
  voices: [],
  hint: "",
  recommended: false,
});

export function ModelCombo(props: ModelComboProps): JSX.Element {
  return (
    <Combo
      class={props.class}
      label={props.label ?? "Модель"}
      free
      value={props.value}
      items={props.list.items().map((m) => ({ value: m.id, title: m.name || m.id, hint: m.recommended ? `советуем · ${m.hint}` : m.hint }))}
      loading={props.list.loading()}
      error={props.list.field() ? false : props.list.error()}
      onOpen={() => void props.list.load()}
      onValue={(id) => props.onValue(props.list.items().find((m) => m.id === id) ?? bare(id))}
    />
  );
}
