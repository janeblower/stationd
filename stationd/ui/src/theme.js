import { createSignal } from "solid-js";

export const THEMES = ["system", "light", "dark"];
export const THEME_NAMES = { system: "Как в системе", light: "Светлая", dark: "Тёмная" };
const KEY = "stationd-theme";

const stored = () => {
  try {
    const t = localStorage.getItem(KEY);
    return THEMES.includes(t) ? t : "system";
  } catch {
    return "system";
  }
};

export const [theme, setThemeSignal] = createSignal(stored());
document.documentElement.dataset.theme = theme();

export function setTheme(next) {
  setThemeSignal(next);
  document.documentElement.dataset.theme = next;
  try {
    localStorage.setItem(KEY, next);
  } catch {}
}

export const cycleTheme = () => setTheme(THEMES[(THEMES.indexOf(theme()) + 1) % THEMES.length]);
