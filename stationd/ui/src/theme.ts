import { createSignal } from "solid-js";
import type { Theme } from "./types.ts";

export const THEMES: ReadonlyArray<Theme> = ["system", "light", "dark"];
export const THEME_NAMES: Record<Theme, string> = { system: "Как в системе", light: "Светлая", dark: "Тёмная" };
const KEY = "stationd-theme";

function isTheme(value: string | null): value is Theme {
  return value === "system" || value === "light" || value === "dark";
}

const stored = (): Theme => {
  try {
    const t = localStorage.getItem(KEY);
    return isTheme(t) ? t : "system";
  } catch {
    return "system";
  }
};

export const [theme, setThemeSignal] = createSignal<Theme>(stored());
document.documentElement.dataset.theme = theme();

export function setTheme(next: Theme): void {
  setThemeSignal(next);
  document.documentElement.dataset.theme = next;
  try {
    localStorage.setItem(KEY, next);
  } catch {
    // Ignore storage errors in restricted contexts.
  }
}

export const cycleTheme = (): void => setTheme(THEMES[(THEMES.indexOf(theme()) + 1) % THEMES.length] ?? "system");
