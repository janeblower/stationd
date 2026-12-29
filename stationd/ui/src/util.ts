import type { JsonObject, JsonValue } from "./types.ts";

export const isObject = (v: unknown): v is JsonObject => typeof v === "object" && v !== null && !Array.isArray(v);
export const isStrings = (v: unknown): v is Array<string> => Array.isArray(v) && v.every((x) => typeof x === "string");
export const isStringMap = (v: unknown): v is Record<string, string> => isObject(v) && Object.values(v).every((x) => typeof x === "string");

/** RFC 7386 merge into a copy; here `null` stays as the value of a key without one in `base`. */
export function merged(base: JsonObject, patch: JsonObject): JsonObject {
  const out: JsonObject = { ...base };
  for (const [k, v] of Object.entries(patch)) {
    const was = out[k];
    out[k] = isObject(v) && isObject(was) ? merged(was, v) : v;
  }
  return out;
}

/** The patch that undoes `patch` on `config`. */
export function inverse(config: JsonObject, patch: JsonObject): JsonObject {
  return Object.fromEntries(
    Object.entries(patch).map(([k, v]): [string, JsonValue] => {
      const was = config[k];
      return [k, isObject(v) && isObject(was) ? inverse(was, v) : (was ?? null)];
    }),
  );
}

/** The patch that makes `was` exactly `now`: keys that went away become `null`. */
export function replacing(was: JsonValue | undefined, now: JsonValue): JsonValue {
  if (!isObject(was) || !isObject(now)) {
    return now;
  }
  const gone = Object.keys(was).flatMap((k): Array<[string, JsonValue]> => (k in now ? [] : [[k, null]]));
  return Object.fromEntries([...gone, ...Object.entries(now).map(([k, v]): [string, JsonValue] => [k, replacing(was[k], v ?? null)])]);
}

export const hasList = (v: JsonValue | undefined): boolean => Array.isArray(v) || (isObject(v) && Object.values(v).some(hasList));

const LATIN: Record<string, string> = Object.fromEntries(
  Array.from("абвгдеёжзийклмнопрстуфхцчшщъыьэюя", (ch, i) => [
    ch,
    "a b v g d e e zh z i y k l m n o p r s t u f h ts ch sh sch - y - e yu ya".split(" ")[i]?.replace("-", "") ?? "",
  ]),
);

/** A folder id made from a title: a Latin letter first, then letters, digits and single underscores. */
export const slug = (text: string): string =>
  Array.from(text.toLowerCase(), (ch) => LATIN[ch] ?? ch)
    .join("")
    .replaceAll(/[^a-z0-9]+/g, "_")
    .replace(/^[^a-z]+/, "")
    .slice(0, 32)
    .replace(/_+$/, "");

/** `base`, or `base2`, `base3`… while the id is taken. */
export function freeId(base: string, taken: ReadonlyArray<string>): string {
  let id = base;
  for (let n = 2; taken.includes(id); n++) {
    id = `${base}${n}`;
  }
  return id;
}

export const seconds = (ms: number, digits = 1): string =>
  `${(ms / 1000).toLocaleString("ru-RU", { minimumFractionDigits: digits, maximumFractionDigits: digits })} с`;

export const money = (v: number | null | undefined): string =>
  typeof v === "number" ? `$${v.toLocaleString("ru-RU", { minimumFractionDigits: 2, maximumFractionDigits: 2 })}` : "—";

/** A moment by the clock where the speaker stands. */
export function zoned(ms: number, opts: Intl.DateTimeFormatOptions, timeZone?: string | null): string {
  try {
    return new Date(ms).toLocaleString("ru-RU", { ...opts, timeZone: timeZone ?? undefined });
  } catch {
    return new Date(ms).toLocaleString("ru-RU", opts);
  }
}

export function download(name: string, text: string): void {
  const url = URL.createObjectURL(new Blob([text], { type: "text/plain" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.click();
  URL.revokeObjectURL(url);
}
