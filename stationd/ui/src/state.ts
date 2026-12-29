import type { Accessor } from "solid-js";
import { createSignal, onCleanup } from "solid-js";
import { apiJson, errorMessage, errorStatus } from "./api.ts";
import { say } from "./dialog.tsx";
import type { Config, ConfigResponse, Home, Integration, JsonObject, ModelsResponse, RouteInfo } from "./types.ts";
import { hasList, inverse, merged } from "./util.ts";

const same = (a: unknown, b: unknown): boolean => JSON.stringify(a) === JSON.stringify(b);

// An answer equal to the last one changes nothing, so a poll leaves open menus and fields alone.
function remote<T extends object>(path: string): readonly [Accessor<T | undefined>, () => Promise<void>] {
  const [value, setValue] = createSignal<T | undefined>(undefined, { equals: same });
  const load = async (): Promise<void> => {
    const next = await apiJson<T>(path);
    setValue(() => next);
  };
  return [value, load];
}

export const [home, loadHome] = remote<Home>("/api/home");
export const [models, loadModels] = remote<ModelsResponse>("/api/models");
export const [skills, loadSkills] = remote<{ integrations: Array<Integration>; routes: Array<RouteInfo> }>("/api/integrations");
export const [saved, loadConfig] = remote<ConfigResponse>("/api/config");

/** The config with the defaults filled in; read only after `loadConfig`. */
export const cfg = (): Config => {
  const s = saved();
  // oxlint-disable-next-line typescript/no-unsafe-type-assertion
  return merged(s?.defaults ?? {}, s?.config ?? {}) as Config;
};

/** Runs `fn`; an error goes to the toast. False if it failed. */
export async function guard(fn: () => Promise<void>): Promise<boolean> {
  try {
    await fn();
    return true;
  } catch (error) {
    if (errorStatus(error) !== 401) {
      say({ bad: true, text: errorMessage(error) });
    }
    return false;
  }
}

/** Reads again what a change could have touched. */
export async function refresh(): Promise<void> {
  await Promise.all([loadConfig(), loadHome(), models() && loadModels(), skills() && loadSkills()]);
}

type PatchOptions = { secrets?: Record<string, string | null>; replace?: boolean };

export async function patch(change: JsonObject, opts: PatchOptions = {}): Promise<void> {
  const revision = opts.replace || hasList(change) ? saved()?.revision : undefined;
  try {
    await apiJson("/api/config", { patch: change, ...opts, revision });
  } catch (error) {
    if (errorStatus(error) !== 409) {
      throw error;
    }
    await loadConfig();
    throw new Error("Настройки успели измениться в другом месте. Свежие уже загружены, повторите действие.", { cause: error });
  }
  await refresh();
}

/** Applies a change at once and offers to take it back. */
export const applyNow = (change: JsonObject, text: string): Promise<boolean> =>
  guard(async () => {
    const back = inverse(saved()?.config ?? {}, change);
    await patch(change);
    say({ text, undo: () => void guard(() => patch(back)) });
  });

// Forms under «Дополнительно» holding edits that are not saved; leaving one asks first.
const unsaved = new Set<object>();
export const hasUnsaved = (): boolean => unsaved.size > 0;
export const dropUnsaved = (): void => unsaved.clear();

export type Draft<T> = { value: Accessor<T>; dirty: Accessor<boolean>; set: (next: T) => void; reset: () => void };

/** A copy of `source()` being edited; until the first edit it follows the source. */
export function createDraft<T extends object>(source: () => T): Draft<T> {
  const key = {};
  const [draft, setDraft] = createSignal<T | null>(null);
  onCleanup(() => unsaved.delete(key));
  return {
    value: () => draft() ?? source(),
    dirty: () => draft() !== null,
    set: (next) => {
      unsaved.add(key);
      setDraft(() => next);
    },
    reset: () => {
      unsaved.delete(key);
      setDraft(null);
    },
  };
}
