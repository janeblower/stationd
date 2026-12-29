import type { JSX } from "@solidjs/web";
import type { Accessor, Setter } from "solid-js";
import { createSignal, createUniqueId, For, onCleanup, onSettled, Show } from "solid-js";
import { errorMessage } from "./api.ts";

export type ToastMessage = {
  text: string;
  bad?: boolean;
  undo?: () => void;
};

const TOAST_MS = 6000;
const [message, setMessage] = createSignal<ToastMessage | null>(null);
let toastTimer: ReturnType<typeof setTimeout> | undefined;

/** Shows a message in the toast; an error stays until it is dismissed. */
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
export function useAction(): ActionState {
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal("");
  const run = async (fn: () => Promise<void>): Promise<void> => {
    setBusy(true);
    setError("");
    try {
      await fn();
    } catch (error) {
      setError(errorMessage(error));
    } finally {
      setBusy(false);
    }
  };
  return { busy, error, setError, run };
}

export function Toast(): JSX.Element {
  return (
    <Show when={message()}>
      {(m) => (
        <div class={["toast", { bad: m().bad }]} role={m().bad ? "alert" : "status"}>
          <span class="grow">{m().text}</span>
          <Show when={m().undo}>
            <button
              type="button"
              class="small"
              onClick={() => {
                const { undo } = m();
                say(null);
                undo?.();
              }}
            >
              Отменить
            </button>
          </Show>
          <button type="button" class="x" aria-label="Закрыть" onClick={() => say(null)}>
            ×
          </button>
        </div>
      )}
    </Show>
  );
}

export type MenuItem = { title: string; danger?: boolean; run: () => void };

/** A «⋯» button with actions; a click elsewhere and Esc close the list. */
export function Menu(props: { label: string; items: ReadonlyArray<MenuItem> }): JSX.Element {
  let list: HTMLDivElement | undefined;
  let button: HTMLButtonElement | undefined;
  const place = (e: ToggleEvent): void => {
    if (e.newState !== "open" || !list || !button) {
      return;
    }
    const r = button.getBoundingClientRect();
    const below = r.bottom + list.offsetHeight + 8 < innerHeight;
    list.style.top = `${below ? r.bottom + 4 : r.top - list.offsetHeight - 4}px`;
    list.style.right = `${Math.max(8, document.documentElement.clientWidth - r.right)}px`;
    // Fixed to the window, it would be left behind by a scroll.
    addEventListener("scroll", () => list?.hidePopover(), { once: true, capture: true });
    focusElement(list.querySelector("button"));
  };
  return (
    <>
      <button
        type="button"
        class="ghost icon-btn"
        ref={button}
        aria-label={props.label}
        title={props.label}
        onClick={() => list?.togglePopover()}
      >
        ⋯
      </button>
      <div class="menu" popover ref={list} onToggle={place}>
        <For each={props.items}>
          {(item) => (
            <button
              type="button"
              class={["ghost", { danger: item.danger }]}
              onClick={() => {
                list?.hidePopover();
                item.run();
              }}
            >
              {item.title}
            </button>
          )}
        </For>
      </div>
    </>
  );
}

export const CancelButton = (props: { onClick: () => void }): JSX.Element => (
  <button type="button" onClick={props.onClick}>
    Отменить
  </button>
);

export function ErrorText(props: { error?: string | false }): JSX.Element {
  return (
    <Show when={props.error}>
      <p class="alert bad" role="alert">
        {props.error}
      </p>
    </Show>
  );
}
