import type { JSX } from "@solidjs/web";
import type { Accessor, Setter } from "solid-js";
import { createSignal, createUniqueId, onCleanup, onSettled, Show, snapshot } from "solid-js";
import { api, errorMessage, isAuthError } from "./api.ts";
import { Text } from "./fields.tsx";
import { cfg } from "./state.ts";
import type { GuardFn, StationConfig } from "./types.ts";

export type ToastMessage = {
  text: string;
  bad?: boolean;
};

const TOAST_MS = 6000;
export const [message, setMessage] = createSignal<ToastMessage | null>(null);
let toastTimer: ReturnType<typeof setTimeout> | undefined;

/** Shows `{text, bad?}` in the toast; an error stays until it is dismissed. */
export function say(m: ToastMessage | null): void {
  setMessage(m);
  clearTimeout(toastTimer);
  if (m && !m.bad) {
    toastTimer = setTimeout(() => setMessage(null), TOAST_MS);
  }
}

const FOCUSABLE = "button, [href], input, select, textarea, summary, [tabindex]:not([tabindex='-1'])";

function isDisabled(el: Element): boolean {
  return "disabled" in el && Boolean(el.disabled);
}

type FocusableElement = Element & { focus: () => void };

function isFocusable(el: Element): el is FocusableElement {
  return "focus" in el && typeof el.focus === "function";
}

export function focusElement(el: Element | null | undefined): void {
  if (el && isFocusable(el)) {
    el.focus();
  }
}

const focusable = (root: ParentNode): Array<Element> =>
  [...root.querySelectorAll(FOCUSABLE)].filter((el) => !isDisabled(el) && !el.closest("[inert]") && el.getClientRects().length > 0);

type ModalProps = {
  title: string;
  class?: string;
  onClose: () => void;
  children: JSX.Element;
};

/**
 * A modal dialog in the page style. Esc, the backdrop and × call `onClose`;
 * the parent closes it by unmounting, and focus goes back to the trigger.
 */
export function Modal(props: ModalProps): JSX.Element {
  let dialog: HTMLDialogElement | undefined;
  let downOnBackdrop = false;
  let closing = false;
  const id = createUniqueId();
  const opener = document.activeElement;
  onSettled(() => {
    if (!dialog) {
      return;
    }
    dialog.showModal();
    const body = dialog.querySelector(".mbody");
    if (!body) {
      return;
    }
    const first = body.querySelector("[autofocus]") ?? body.querySelector("input, select, textarea") ?? focusable(body)[0];
    focusElement(first);
  });
  // While the dialog is open the page is inert and refuses focus, so close it first.
  onCleanup(() => {
    closing = true;
    if (dialog?.open) {
      dialog.close();
    }
    if (opener?.isConnected) {
      focusElement(opener);
    }
  });
  // showModal makes the page inert, but Tab would still leave for the browser's own controls.
  const trap = (e: KeyboardEvent): void => {
    if (e.key !== "Tab" || !dialog) {
      return;
    }
    const items = focusable(dialog);
    const first = items[0];
    const last = items.at(-1);
    if (e.shiftKey && document.activeElement === first) {
      e.preventDefault();
      focusElement(last);
    } else if (!e.shiftKey && document.activeElement === last) {
      e.preventDefault();
      focusElement(first);
    }
  };
  return (
    <dialog
      ref={dialog}
      class={["modal", props.class]}
      aria-modal="true"
      aria-labelledby={id}
      onKeyDown={trap}
      onCancel={(e) => {
        e.preventDefault();
        props.onClose();
      }}
      onClose={() => {
        if (!closing) {
          props.onClose();
        }
      }}
      onPointerDown={(e) => {
        downOnBackdrop = e.target === dialog;
      }}
      onClick={(e) => {
        if (downOnBackdrop && e.target === dialog) {
          props.onClose();
        }
      }}
    >
      <header>
        <h2 id={id}>{props.title}</h2>
        <button type="button" class="x" aria-label="Закрыть" title="Закрыть" onClick={props.onClose}>
          ×
        </button>
      </header>
      <div class="mbody">{props.children}</div>
    </dialog>
  );
}

export type AskOptions = {
  title: string;
  text?: string;
  action: string;
  safe?: boolean;
};

type AskRequest = AskOptions & {
  resolve: (yes: boolean) => void;
};

const [asking, setAsking] = createSignal<AskRequest | null>(null);

/** An in-page confirm: resolves true when the action is chosen. */
export const ask = (opts: AskOptions): Promise<boolean> =>
  new Promise((resolve) => {
    setAsking({ ...opts, resolve });
  });

export function AskHost(): JSX.Element {
  return (
    <Show when={asking()} keyed>
      {(a) => {
        const answer = (yes: boolean): void => {
          setAsking(null);
          a.resolve(yes);
        };
        return (
          <Modal title={a.title} class="ask" onClose={() => answer(false)}>
            <Show when={a.text}>
              <p>{a.text}</p>
            </Show>
            <div class="bar end">
              <span class="grow" />
              <button type="button" autofocus onClick={() => answer(false)}>
                Отменить
              </button>
              <button type="button" class={a.safe ? "primary" : "destructive"} onClick={() => answer(true)}>
                {a.action}
              </button>
            </div>
          </Modal>
        );
      }}
    </Show>
  );
}

export type ActionState = {
  busy: Accessor<boolean>;
  error: Accessor<string>;
  setError: Setter<string>;
  run: (fn: () => Promise<void>) => Promise<void>;
};

/** Runs a dialog's action; errors stay in the dialog, since the toast is behind it. */
export function useAction(guard: GuardFn): ActionState {
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal("");
  const run = async (fn: () => Promise<void>): Promise<void> => {
    setBusy(true);
    setError("");
    try {
      await fn();
    } catch (error) {
      if (isAuthError(error)) {
        void guard(() => Promise.reject(error));
      } else {
        setError(errorMessage(error));
      }
    } finally {
      setBusy(false);
    }
  };
  return { busy, error, setError, run };
}

export function ErrorText(props: { error?: string | false }): JSX.Element {
  return (
    <Show when={props.error}>
      <p class="alert bad" role="alert">
        {props.error}
      </p>
    </Show>
  );
}

const LATIN: Record<string, string> = {
  а: "a",
  б: "b",
  в: "v",
  г: "g",
  д: "d",
  е: "e",
  ё: "e",
  ж: "zh",
  з: "z",
  и: "i",
  й: "y",
  к: "k",
  л: "l",
  м: "m",
  н: "n",
  о: "o",
  п: "p",
  р: "r",
  с: "s",
  т: "t",
  у: "u",
  ф: "f",
  х: "h",
  ц: "ts",
  ч: "ch",
  ш: "sh",
  щ: "sch",
  ъ: "",
  ы: "y",
  ь: "",
  э: "e",
  ю: "yu",
  я: "ya",
};

/** An id for config keys: Latin lowercase, digits and single underscores. */
export const slug = (text: string | undefined): string =>
  Array.from((text ?? "").toLowerCase(), (ch) => LATIN[ch] ?? ch)
    .join("")
    .replaceAll(/[^a-z0-9]+/g, "_")
    .slice(0, 40)
    .replaceAll(/^_+|_+$/g, "");

export function idProblem(id: string, taken: ReadonlyArray<string>): string {
  if (!id) {
    return "Нужен id.";
  }
  if (!/^[a-z0-9_]+$/.test(id) || id.includes("__")) {
    return "Id — латинские строчные буквы, цифры и одиночные _.";
  }
  if (taken.includes(id)) {
    return `Id «${id}» уже занят.`;
  }
  return "";
}

export type NamedState = {
  title: Accessor<string>;
  setTitle: Setter<string>;
  shown: () => string;
  id: () => string;
  setId: Setter<string | null>;
};

/** A title and an id made from it; the id follows the title until edited by hand. */
export function createNamed(fallback?: () => string): NamedState {
  const [title, setTitle] = createSignal("");
  const [own, setOwn] = createSignal<string | null>(null);
  const shown = (): string => title() || fallback?.() || "";
  return { title, setTitle, shown, id: () => own() ?? slug(shown()), setId: setOwn };
}

type TitleIdProps = {
  named: NamedState;
  label?: string;
  idLabel?: string;
  placeholder?: string;
  error?: string | false;
};

export function TitleId(props: TitleIdProps): JSX.Element {
  const n = props.named;
  return (
    <>
      <Text label={props.label ?? "Название"} placeholder={props.placeholder} value={n.title()} onValue={n.setTitle} />
      <Text label={props.idLabel ?? "Id (латиница)"} value={n.id()} error={props.error} onValue={(v) => n.setId(v.trim())} />
    </>
  );
}

/** The config with `apply` done to a copy; nothing is changed. */
export function merged(apply: (c: StationConfig) => void): StationConfig {
  const c = structuredClone(snapshot(cfg));
  apply(c);
  return c;
}

/** Lets stationd validate plugin `id` as `apply` would leave it; throws its error. */
export async function checkPlugin(apply: (c: StationConfig) => void, id: string): Promise<void> {
  await api("/api/plugins/check", { config: snapshot(cfg), plugin: { id, ...merged(apply).plugins?.[id] } });
}
