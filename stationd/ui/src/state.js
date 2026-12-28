import { createSignal, createStore } from "solid-js";

// The whole config as the server sent it: fields the UI does not know about
// are kept and sent back untouched.
export const [cfg, setCfg] = createStore({});
// Provider name -> whether its key file holds a key.
export const [keys, setKeys] = createStore({});
// Provider name -> a key typed in but not saved yet. Never read back from the server.
export const [newKeys, setNewKeys] = createStore({});
// The same two for the secrets of http connections, by connection id.
export const [connKeys, setConnKeys] = createStore({});
export const [newConnKeys, setNewConnKeys] = createStore({});
// The config as last loaded; edits are measured against it.
const [saved, setSaved] = createSignal({});
// Of the config file the edits started from; a save from an older one is refused.
let loadedRevision = "";
export const revision = () => loadedRevision;

export function loaded(config, keyState, connKeyState, rev) {
  loadedRevision = rev;
  setCfg(() => config);
  setSaved(structuredClone(config));
  setKeys(() => keyState);
  setNewKeys(() => ({}));
  setConnKeys(() => connKeyState ?? {});
  setNewConnKeys(() => ({}));
}

export const edit = setCfg;

/** A provider's kind; providers without one are OpenAI-compatible. */
export const kindOf = (p) => p?.kind ?? "openai";

/** Whether provider `p` can serve chain `stage` (stt, llm or tts). */
export function serves(p, stage) {
  const kind = kindOf(p);
  if (kind === "openai" || kind === "alice") return true;
  if (stage === "llm") return false;
  if (kind === "websocket") return stage === "stt";
  if (kind === "http") return !!p[stage];
  return true;
}

/** The name of the first Alice provider, if any. */
export const aliceName = () => Object.keys(cfg.providers ?? {}).find((n) => kindOf(cfg.providers[n]) === "alice");
export const aliceOn = () => Object.values(cfg.providers ?? {}).some((p) => kindOf(p) === "alice" && p.enabled);
/** Alice works through the speaker's own account, not through aliced. */
export const aliceNative = () => !!cfg.yandex?.enabled;
/** With no chain to go along, native Alice takes the phrases whole. */
export const aliceTakesPhrases = () => aliceNative() && ["stt", "llm", "tts"].some((list) => !cfg[list]?.length);

/** Provider names, or only those that can serve `stage`. */
export const providerNames = (stage) =>
  Object.entries(cfg.providers ?? {})
    .filter(([, p]) => !stage || serves(p, stage))
    .map(([n]) => n);

/** Connection ids of `type` across all packages. */
export const connectionIds = (type) =>
  Object.values(cfg.plugins ?? {}).flatMap((p) =>
    Object.entries(p.connections ?? {})
      .filter(([, c]) => c.type === type)
      .map(([id]) => id),
  );
export const voiceNames = () => (cfg.tts ?? []).map((r) => r.name);

export const getPath = (obj, path) => path.split(".").reduce((v, k) => v?.[k], obj);
export const savedValue = (path) => getPath(saved(), path);
export const savedConfig = saved;

export function setPath(obj, path, value) {
  const ks = path.split(".");
  const last = ks.pop();
  put(
    ks.reduce((o, k) => (o[k] ??= {}), obj),
    last,
    value,
  );
}

/** Removes `path` if it is an empty object, then each parent left empty. */
export function prune(obj, path) {
  const ks = path.split(".");
  for (let n = ks.length; n > 0; n--) {
    const parent = n > 1 ? getPath(obj, ks.slice(0, n - 1).join(".")) : obj;
    const v = parent?.[ks[n - 1]];
    const empty = v && typeof v === "object" && !Array.isArray(v) && !Object.keys(v).length;
    if (v !== undefined && !empty) return;
    if (parent) delete parent[ks[n - 1]];
  }
}

export function put(obj, key, value) {
  if (value === undefined || value === "") delete obj[key];
  else obj[key] = value;
}

// Arrays count as one value: a reordered chain is one change, not one per field.
// An empty object is a value too: a section switched on with server defaults.
function flatten(value, path, out) {
  if (value && typeof value === "object" && !Array.isArray(value) && Object.keys(value).length) {
    for (const k of Object.keys(value)) flatten(value[k], path ? `${path}.${k}` : k, out);
  } else out[path] = JSON.stringify(value);
  return out;
}

/** Paths that differ from the loaded config, plus providers with a new key. */
export function changes() {
  const now = flatten(cfg, "", {});
  const was = flatten(saved(), "", {});
  const paths = [...new Set([...Object.keys(now), ...Object.keys(was)])].filter((p) => now[p] !== was[p]);
  for (const n of Object.keys(newKeys)) paths.push(`providers.${n}.key`);
  for (const id of Object.keys(newConnKeys)) paths.push(`connections.${id}.secret`);
  return paths.sort();
}

export const changedUnder = (prefixes) =>
  changes().filter((p) => prefixes.some((pre) => p === pre || p.startsWith(`${pre}.`)));
