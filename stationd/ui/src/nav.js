import { createSignal } from "solid-js";

export const PAGES = {
  overview: "Сводка",
  talks: "Разговоры",
  path: "Путь фразы",
  skills: "Навыки",
  connections: "Подключения",
  providers: "Провайдеры",
  wifi: "Wi-Fi",
  settings: "Настройки",
};
export const GROUPS = [
  ["Наблюдение", ["overview", "talks"]],
  ["Настройка", ["path", "skills", "connections", "providers"]],
  ["Система", ["wifi", "settings"]],
];
// Links saved before the sections were merged keep working.
const ALIASES = { chains: "path", router: "path/route", tools: "skills/tools", log: "talks" };

export function parseHash(hash) {
  const raw = hash.replace(/^#/, "");
  const parts = (ALIASES[raw] ?? raw).split("/").map((p) => decodeURIComponent(p));
  const page = Object.hasOwn(PAGES, parts[0]) ? parts[0] : "overview";
  return { page, rest: page === parts[0] ? parts.slice(1) : [] };
}

export const [route, setRoute] = createSignal(parseHash(location.hash));

/** The hash for a page and its sub-path, each part escaped. */
export const href = (...parts) => "#" + parts.filter((p) => p != null && p !== "").map(encodeURIComponent).join("/");

export const isAlias = (hash) => Object.hasOwn(ALIASES, hash.replace(/^#/, ""));
