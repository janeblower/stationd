import { createSignal } from "solid-js";

export const TABS = { home: "Главная", models: "Модели", skills: "Навыки", more: "Дополнительно" } as const;
export type TabId = keyof typeof TABS;
export const TAB_IDS: ReadonlyArray<TabId> = ["home", "models", "skills", "more"];

export type NavRoute = { tab: TabId; rest: Array<string> };

const isTab = (value: string): value is TabId => Object.hasOwn(TABS, value);

export function parseHash(hash: string): NavRoute {
  const [head = "", ...rest] = hash
    .replace(/^#/, "")
    .split("/")
    .map((p) => decodeURIComponent(p));
  return isTab(head) ? { tab: head, rest } : { tab: "home", rest: [] };
}

export const [route, setRoute] = createSignal<NavRoute>(parseHash(location.hash));

/** The hash for a page and its sub-path, each part escaped. */
export const href = (...parts: ReadonlyArray<string>): string => `#${parts.map((p) => encodeURIComponent(p)).join("/")}`;

export const go = (...parts: ReadonlyArray<string>): void => {
  location.hash = href(...parts);
};
