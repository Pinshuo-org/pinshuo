import { createContext, useCallback, useContext, useEffect, useMemo, useState, type ReactNode } from "react";

export type ThemePref = "system" | "light" | "dark";
export type ResolvedTheme = "light" | "dark";

export const THEME_KEY = "pinshuo-records.theme";
/** The browser UI color (PWA status bar, mobile address bar): the accent in light, the page background in dark. */
const BROWSER_COLOR: Record<ResolvedTheme, string> = { light: "#2554e8", dark: "#0e1320" };

export function readThemePref(): ThemePref {
  try {
    const stored = localStorage.getItem(THEME_KEY);
    return stored === "light" || stored === "dark" ? stored : "system";
  } catch {
    return "system"; // storage can be blocked; the choice then lasts for this visit only
  }
}

function systemTheme(): ResolvedTheme {
  return typeof window !== "undefined" && window.matchMedia?.("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

/**
 * Puts the resolved theme on `<html data-theme>`: styles.css keys its dark tokens off it.
 * index.html runs the same decision before the first paint, so the page never flashes the wrong theme.
 */
export function applyTheme(theme: ResolvedTheme): void {
  document.documentElement.dataset.theme = theme;
  // index.html ships one theme-color per system scheme. A manual choice can disagree with the system, so collapse them into one.
  const metas = document.querySelectorAll<HTMLMetaElement>('meta[name="theme-color"]');
  const [first, ...rest] = Array.from(metas);
  for (const extra of rest) extra.remove();
  if (first) {
    first.removeAttribute("media");
    first.content = BROWSER_COLOR[theme];
  }
}

type Theme = { pref: ThemePref; resolved: ResolvedTheme; setPref: (pref: ThemePref) => void };

const Context = createContext<Theme>({ pref: "system", resolved: "light", setPref: () => {} });

export function ThemeProvider({ children }: { children: ReactNode }) {
  const [pref, setPrefState] = useState<ThemePref>(readThemePref);
  const [system, setSystem] = useState<ResolvedTheme>(systemTheme);

  // Follow the operating system while the preference is "system".
  useEffect(() => {
    const query = window.matchMedia?.("(prefers-color-scheme: dark)");
    if (!query) return;
    const onChange = () => setSystem(query.matches ? "dark" : "light");
    query.addEventListener("change", onChange);
    return () => query.removeEventListener("change", onChange);
  }, []);

  const resolved = pref === "system" ? system : pref;
  useEffect(() => applyTheme(resolved), [resolved]);

  const setPref = useCallback((next: ThemePref) => {
    setPrefState(next);
    try {
      if (next === "system") localStorage.removeItem(THEME_KEY);
      else localStorage.setItem(THEME_KEY, next);
    } catch {
      // not remembered; see readThemePref
    }
  }, []);

  const value = useMemo(() => ({ pref, resolved, setPref }), [pref, resolved, setPref]);
  return <Context.Provider value={value}>{children}</Context.Provider>;
}

export function useTheme(): Theme {
  return useContext(Context);
}
