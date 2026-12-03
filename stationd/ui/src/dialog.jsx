import { createSignal, createUniqueId, onCleanup, onSettled, Show, snapshot } from "solid-js";
import { AuthError, api } from "./api.js";
import { Text } from "./fields.jsx";
import { cfg } from "./state.js";

const TOAST_MS = 6000;
export const [message, setMessage] = createSignal(null);
let toastTimer;
/** Shows `{text, bad?}` in the toast; an error stays until it is dismissed. */
export function say(m) {
  setMessage(m);
  clearTimeout(toastTimer);
  if (m && !m.bad) toastTimer = setTimeout(() => setMessage(null), TOAST_MS);
}

const FOCUSABLE = "button, [href], input, select, textarea, summary, [tabindex]:not([tabindex='-1'])";
const focusable = (root) =>
  [...root.querySelectorAll(FOCUSABLE)].filter((el) => !el.disabled && !el.closest("[inert]") && el.getClientRects().length);

/**
 * A modal dialog in the page style. Esc, the backdrop and × call `onClose`;
 * the parent closes it by unmounting, and focus goes back to the trigger.
 */
export function Modal(props) {
  let dialog;
  let downOnBackdrop = false;
  let closing = false;
  const id = createUniqueId();
  const opener = document.activeElement;
  onSettled(() => {
    dialog.showModal();
    const body = dialog.querySelector(".mbody");
    const first = body.querySelector("[autofocus]") ?? body.querySelector("input, select, textarea") ?? focusable(body)[0];
    first?.focus();
  });
  // While the dialog is open the page is inert and refuses focus, so close it first.
  onCleanup(() => {
    closing = true;
    if (dialog.open) dialog.close();
    if (opener?.isConnected) opener.focus();
  });
  // showModal makes the page inert, but Tab would still leave for the browser's own controls.
  const trap = (e) => {
    if (e.key !== "Tab") return;
    const items = focusable(dialog);
    const [first, last] = [items[0], items.at(-1)];
    if (e.shiftKey && document.activeElement === first) {
      e.preventDefault();
      last.focus();
    } else if (!e.shiftKey && document.activeElement === last) {
      e.preventDefault();
      first.focus();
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
      onClose={() => closing || props.onClose()}
      onPointerDown={(e) => (downOnBackdrop = e.target === dialog)}
      onClick={(e) => downOnBackdrop && e.target === dialog && props.onClose()}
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

const [asking, setAsking] = createSignal(null);

/** An in-page confirm: resolves true when the action is chosen. */
export const ask = (opts) => new Promise((resolve) => setAsking({ ...opts, resolve }));

export function AskHost() {
  return (
    <Show when={asking()} keyed>
      {(a) => {
        const answer = (yes) => {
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

/** Runs a dialog's action; errors stay in the dialog, since the toast is behind it. */
export function useAction(guard) {
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal("");
  const run = async (fn) => {
    setBusy(true);
    setError("");
    try {
      await fn();
    } catch (e) {
      if (e instanceof AuthError) guard(() => Promise.reject(e));
      else setError(e.message);
    } finally {
      setBusy(false);
    }
  };
  return { busy, error, setError, run };
}

export function ErrorText(props) {
  return (
    <Show when={props.error}>
      <p class="alert bad" role="alert">
        {props.error}
      </p>
    </Show>
  );
}

const LATIN = {
  а: "a", б: "b", в: "v", г: "g", д: "d", е: "e", ё: "e", ж: "zh", з: "z", и: "i", й: "y", к: "k", л: "l", м: "m",
  н: "n", о: "o", п: "p", р: "r", с: "s", т: "t", у: "u", ф: "f", х: "h", ц: "ts", ч: "ch", ш: "sh", щ: "sch",
  ъ: "", ы: "y", ь: "", э: "e", ю: "yu", я: "ya",
};

/** An id for config keys: Latin lowercase, digits and single underscores. */
export const slug = (text) =>
  [...(text ?? "").toLowerCase()]
    .map((ch) => LATIN[ch] ?? ch)
    .join("")
    .replace(/[^a-z0-9]+/g, "_")
    .slice(0, 40)
    .replace(/^_+|_+$/g, "");

export function idProblem(id, taken) {
  if (!id) return "Нужен id.";
  if (!/^[a-z0-9_]+$/.test(id) || id.includes("__")) return "Id — латинские строчные буквы, цифры и одиночные _.";
  if (taken.includes(id)) return `Id «${id}» уже занят.`;
  return "";
}

/** A title and an id made from it; the id follows the title until edited by hand. */
export function createNamed(fallback) {
  const [title, setTitle] = createSignal("");
  const [own, setOwn] = createSignal(null);
  const shown = () => title() || fallback?.() || "";
  return { title, setTitle, shown, id: () => own() ?? slug(shown()), setId: setOwn };
}

export function TitleId(props) {
  const n = props.named;
  return (
    <>
      <Text label={props.label ?? "Название"} placeholder={props.placeholder} value={n.title()} onValue={n.setTitle} />
      <Text label={props.idLabel ?? "Id (латиница)"} value={n.id()} error={props.error} onValue={(v) => n.setId(v.trim())} />
    </>
  );
}

/** The config with `apply` done to a copy; nothing is changed. */
export function merged(apply) {
  const c = structuredClone(snapshot(cfg));
  apply(c);
  return c;
}

/** Lets stationd validate plugin `id` as `apply` would leave it; throws its error. */
export async function checkPlugin(apply, id) {
  await api("/api/plugins/check", { config: snapshot(cfg), plugin: { id, ...merged(apply).plugins[id] } });
}
