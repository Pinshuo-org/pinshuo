import { createContext, useCallback, useContext, useEffect, useMemo, useState, type ReactNode } from "react";
import { setFormatLocale } from "../format";
import { en, type MessageKey } from "./en";
import { zh } from "./zh";

export type { MessageKey } from "./en";
export type Locale = "en" | "zh";
export type Params = Record<string, string | number>;
export type Translate = (key: MessageKey, params?: Params) => string;

/** Each language is named in itself, so a reader who cannot read the current one can still find theirs. */
export const LOCALES: Array<{ value: Locale; label: string; htmlLang: string; intl: string }> = [
  { value: "en", label: "English", htmlLang: "en", intl: "en-US" },
  { value: "zh", label: "简体中文", htmlLang: "zh-CN", intl: "zh-CN" },
];

export const LOCALE_KEY = "pinshuo-records.locale";

const MESSAGES: Record<Locale, Record<MessageKey, string>> = { en, zh };

function fill(text: string, params?: Params): string {
  if (!params) return text;
  return text.replace(/\{(\w+)\}/g, (whole, name: string) => (name in params ? String(params[name]) : whole));
}

export function makeT(locale: Locale): Translate {
  const messages = MESSAGES[locale];
  return (key, params) => fill(messages[key], params);
}

/** The first browser language that is Chinese or English wins; anything else falls back to English. */
export function detectLocale(languages: readonly string[]): Locale {
  for (const tag of languages) {
    const lower = tag.toLowerCase();
    if (lower.startsWith("zh")) return "zh";
    if (lower.startsWith("en")) return "en";
  }
  return "en";
}

function browserLanguages(): readonly string[] {
  if (typeof navigator === "undefined") return [];
  return navigator.languages?.length ? navigator.languages : [navigator.language ?? ""];
}

function readStoredLocale(): Locale | null {
  try {
    const stored = localStorage.getItem(LOCALE_KEY);
    return stored === "en" || stored === "zh" ? stored : null;
  } catch {
    return null; // storage can be blocked (private mode, strict settings); the choice then lasts for this visit only
  }
}

export type RichTags = Partial<Record<"b" | "code", (children: string, key: number) => ReactNode>>;

/**
 * Renders a message that carries `<b>…</b>` or `<code>…</code>`. The template is split before the placeholders are filled,
 * so a value that happens to contain angle brackets (an engine name, say) stays plain text.
 */
function richText(locale: Locale, key: MessageKey, params: Params | undefined, tags: RichTags): ReactNode[] {
  const template = MESSAGES[locale][key];
  const parts: ReactNode[] = [];
  const pattern = /<(b|code)>(.*?)<\/\1>/g;
  let last = 0;
  let match: RegExpExecArray | null;
  while ((match = pattern.exec(template))) {
    if (match.index > last) parts.push(fill(template.slice(last, match.index), params));
    const render = tags[match[1] as "b" | "code"];
    const inner = fill(match[2]!, params);
    parts.push(render ? render(inner, parts.length) : inner);
    last = match.index + match[0].length;
  }
  if (last < template.length) parts.push(fill(template.slice(last), params));
  return parts;
}

type I18n = {
  locale: Locale;
  setLocale: (locale: Locale) => void;
  t: Translate;
  rich: (key: MessageKey, params?: Params, tags?: RichTags) => ReactNode[];
};

// Without a provider (a view rendered on its own in a test) the page reads as English.
const FALLBACK: I18n = {
  locale: "en",
  setLocale: () => {},
  t: makeT("en"),
  rich: (key, params, tags = {}) => richText("en", key, params, tags),
};

const Context = createContext<I18n>(FALLBACK);

export function LocaleProvider({ children }: { children: ReactNode }) {
  const [locale, setLocaleState] = useState<Locale>(() => readStoredLocale() ?? detectLocale(browserLanguages()));
  // Numbers are formatted by plain functions outside React, so the format locale is set while rendering, before any child reads it.
  setFormatLocale(LOCALES.find((l) => l.value === locale)!.intl);

  useEffect(() => {
    document.documentElement.lang = LOCALES.find((l) => l.value === locale)!.htmlLang;
  }, [locale]);

  const setLocale = useCallback((next: Locale) => {
    setLocaleState(next);
    try {
      localStorage.setItem(LOCALE_KEY, next);
    } catch {
      // not remembered; see readStoredLocale
    }
  }, []);

  const value = useMemo<I18n>(
    () => ({ locale, setLocale, t: makeT(locale), rich: (key, params, tags = {}) => richText(locale, key, params, tags) }),
    [locale, setLocale],
  );
  return <Context.Provider value={value}>{children}</Context.Provider>;
}

export function useI18n(): I18n {
  return useContext(Context);
}
