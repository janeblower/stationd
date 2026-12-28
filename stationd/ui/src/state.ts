import { createSignal, createStore } from "solid-js";
import type { ChainStage, ConnectionType, JsonValue, ProviderConfig, ProviderKind, StationConfig } from "./types.ts";

// The whole config as the server sent it: fields the UI does not know about
// are kept and sent back untouched.
export const [cfg, setCfg] = createStore<StationConfig>({});
// Provider name -> whether its key file holds a key.
export const [keys, setKeys] = createStore<Record<string, boolean>>({});
// Provider name -> a key typed in but not saved yet. Never read back from the server.
export const [newKeys, setNewKeys] = createStore<Record<string, string>>({});
// The same two for the secrets of http connections, by connection id.
export const [connKeys, setConnKeys] = createStore<Record<string, boolean>>({});
export const [newConnKeys, setNewConnKeys] = createStore<Record<string, string>>({});
// The config as last loaded; edits are measured against it.
const [saved, setSaved] = createSignal<StationConfig>({});
// Of the config file the edits started from; a save from an older one is refused.
let loadedRevision = "";
export const revision = (): string => loadedRevision;

export function loaded(
  config: StationConfig,
  keyState: Record<string, boolean>,
  connKeyState: Record<string, boolean> | undefined,
  rev: string,
): void {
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
export const kindOf = (p: ProviderConfig | undefined): ProviderKind => p?.kind ?? "openai";

/** Whether provider `p` can serve chain `stage` (stt, llm or tts). */
export function serves(p: ProviderConfig | undefined, stage: ChainStage): boolean {
  const kind = kindOf(p);
  if (kind === "openai" || kind === "alice") {
    return true;
  }
  if (stage === "llm") {
    return false;
  }
  if (kind === "websocket") {
    return stage === "stt";
  }
  if (kind === "http") {
    return Boolean(p?.[stage]);
  }
  return true;
}

/** The name of the first Alice provider, if any. */
export const aliceName = (): string | undefined => Object.entries(cfg.providers ?? {}).find(([, p]) => kindOf(p) === "alice")?.[0];
export const aliceOn = (): boolean => Object.values(cfg.providers ?? {}).some((p) => kindOf(p) === "alice" && p.enabled);
/** Alice works through the speaker's own account, not through aliced. */
export const aliceNative = (): boolean => Boolean(cfg.yandex?.enabled);
/** With no chain to go along, native Alice takes the phrases whole. */
export const aliceTakesPhrases = (): boolean => aliceNative() && !(cfg.stt?.length && cfg.llm?.length && cfg.tts?.length);

/** Provider names, or only those that can serve `stage`. */
export const providerNames = (stage?: ChainStage): Array<string> =>
  Object.entries(cfg.providers ?? {}).flatMap(([n, p]) => (!stage || serves(p, stage) ? [n] : []));

/** Connection ids of `type` across all packages. */
export const connectionIds = (type: ConnectionType): Array<string> =>
  Object.values(cfg.plugins ?? {}).flatMap((p) => Object.entries(p.connections ?? {}).flatMap(([id, c]) => (c.type === type ? [id] : [])));

export const voiceNames = (): Array<string> => (cfg.tts ?? []).map((r) => r.name);

type DynamicRecord = { [key: string]: JsonValue | DynamicRecord | undefined };

function asRecord(value: unknown): DynamicRecord | undefined {
  if (typeof value === "object" && value !== null && !Array.isArray(value)) {
    // oxlint-disable-next-line typescript/no-unsafe-type-assertion
    return value as DynamicRecord;
  }
  return undefined;
}

export function getPath(obj: unknown, path: string): JsonValue | undefined {
  let current: unknown = obj;
  for (const key of path.split(".")) {
    const rec = asRecord(current);
    if (!rec) {
      return undefined;
    }
    current = rec[key];
  }
  // oxlint-disable-next-line typescript/no-unsafe-type-assertion
  return current as JsonValue | undefined;
}

export const savedValue = (path: string): JsonValue | undefined => getPath(saved(), path);
export const savedConfig = saved;

export function setPath(obj: unknown, path: string, value: JsonValue | undefined, keep = false): void {
  const ks = path.split(".");
  const last = ks.pop();
  if (last === undefined) {
    return;
  }
  let cur = asRecord(obj);
  if (!cur) {
    return;
  }
  for (const k of ks) {
    let next = asRecord(cur[k]);
    if (!next) {
      next = {};
      cur[k] = next;
    }
    cur = next;
  }
  if (keep) {
    cur[last] = value;
  } else {
    put(cur, last, value);
  }
}

/** Removes `path` if it is an empty object, then each parent left empty. */
export function prune(obj: unknown, path: string): void {
  const ks = path.split(".");
  for (let n = ks.length; n > 0; n--) {
    const parent = asRecord(n > 1 ? getPath(obj, ks.slice(0, n - 1).join(".")) : obj);
    const key = ks[n - 1];
    if (!parent || key === undefined) {
      continue;
    }
    const v = parent[key];
    const empty = typeof v === "object" && v !== null && !Array.isArray(v) && Object.keys(v).length === 0;
    if (v !== undefined && !empty) {
      return;
    }
    delete parent[key];
  }
}

export function put<T extends Record<string, unknown>, K extends keyof T & string>(obj: T, key: K, value: T[K] | "" | undefined): void {
  if (value === undefined || value === "") {
    delete obj[key];
  } else {
    obj[key] = value;
  }
}

// Arrays count as one value: a reordered chain is one change, not one per field.
// An empty object is a value too: a section switched on with server defaults.
function flatten(value: unknown, path: string, out: Record<string, string | undefined>): Record<string, string | undefined> {
  const rec = asRecord(value);
  if (rec && Object.keys(rec).length > 0) {
    for (const k of Object.keys(rec)) {
      flatten(rec[k], path ? `${path}.${k}` : k, out);
    }
  } else {
    out[path] = JSON.stringify(value);
  }
  return out;
}

/** Paths that differ from the loaded config, plus providers with a new key. */
export function changes(): Array<string> {
  const now = flatten(cfg, "", {});
  const was = flatten(saved(), "", {});
  const paths = [...new Set([...Object.keys(now), ...Object.keys(was)])].filter((p) => now[p] !== was[p]);
  for (const n of Object.keys(newKeys)) {
    paths.push(`providers.${n}.key`);
  }
  for (const id of Object.keys(newConnKeys)) {
    paths.push(`connections.${id}.secret`);
  }
  return paths.sort((a, b) => a.localeCompare(b));
}

export const changedUnder = (prefixes: ReadonlyArray<string>): Array<string> =>
  changes().filter((p) => prefixes.some((pre) => p === pre || p.startsWith(`${pre}.`)));
