import { createSignal } from "solid-js";
import type { PageId } from "./types.ts";

export const PAGES: Record<PageId, string> = {
  overview: "Сводка",
  talks: "Разговоры",
  path: "Путь фразы",
  skills: "Навыки",
  connections: "Подключения",
  providers: "Провайдеры",
  wifi: "Wi-Fi",
  settings: "Настройки",
};

export const PAGE_IDS: ReadonlyArray<PageId> = ["overview", "talks", "path", "skills", "connections", "providers", "wifi", "settings"];

export const GROUPS: ReadonlyArray<readonly [string, ReadonlyArray<PageId>]> = [
  ["Наблюдение", ["overview", "talks"]],
  ["Настройка", ["path", "skills", "connections", "providers"]],
  ["Система", ["wifi", "settings"]],
];

// Links saved before the sections were merged keep working.
const ALIASES: Record<string, string> = { chains: "path", router: "path/route", tools: "skills/tools", log: "talks" };

export type Route = {
  page: PageId;
  rest: Array<string>;
};

function isPageId(value: string): value is PageId {
  return Object.hasOwn(PAGES, value);
}

export function parseHash(hash: string): Route {
  const raw = hash.replace(/^#/, "");
  const parts = (ALIASES[raw] ?? raw).split("/").map((p) => decodeURIComponent(p));
  const head = parts[0] ?? "";
  const page: PageId = isPageId(head) ? head : "overview";
  return { page, rest: page === head ? parts.slice(1) : [] };
}

export const [route, setRoute] = createSignal<Route>(parseHash(location.hash));

/** The hash for a page and its sub-path, each part escaped. */
export const href = (...parts: ReadonlyArray<string | undefined | null>): string =>
  `#${parts.flatMap((p) => (p !== null && p !== undefined && p !== "" ? [encodeURIComponent(p)] : [])).join("/")}`;

export const isAlias = (hash: string): boolean => Object.hasOwn(ALIASES, hash.replace(/^#/, ""));
