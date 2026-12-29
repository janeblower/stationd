import { createSignal } from "solid-js";
import type { Theme } from "./types.ts";

export const THEMES: ReadonlyArray<Theme> = ["system", "light", "dark"];
export const THEME_NAMES: Record<Theme, string> = { system: "Как в системе", light: "Светлая", dark: "Тёмная" };
const KEY = "stationd-theme";

const kept = localStorage.getItem(KEY);
export const [theme, setThemeSignal] = createSignal<Theme>(THEMES.find((t) => t === kept) ?? "system");
document.documentElement.dataset.theme = theme();

export function setTheme(next: Theme): void {
  setThemeSignal(next);
  document.documentElement.dataset.theme = next;
  localStorage.setItem(KEY, next);
}
