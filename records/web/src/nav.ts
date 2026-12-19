import type { LucideIcon } from "lucide-react";
import { Activity, AudioLines, BookA, Boxes, ChartColumn, Clock, Gauge, LayoutDashboard, Mic, Radar, Scale, ScanText, Table2, Keyboard, Workflow } from "lucide-react";
import type { LangFilter } from "./api";
import type { MessageKey } from "./i18n";

/**
 * The records center's menu tree: two levels (group → page). A group can also be a direct link to a single page.
 * Routes use the hash (`#/stats/daily`): the page is a static shell plus PWA, with no dependence on server fallback, on the dev server too.
 * To add a page, change only this file and `PageView` in App.tsx.
 */
export type PageId =
  | "overview"
  | "stats-output"
  | "stats-input"
  | "stats-daily"
  | "stats-hourly"
  | "quality-pinyin"
  | "quality-speech"
  | "engines-pinyin"
  | "engines-speech"
  | "engines-selection"
  | "vocab-all"
  | "vocab-zh"
  | "vocab-en"
  | "utterances"
  | "status";

export type NavPage = {
  id: PageId;
  /** Menu and page title, as a message key so it follows the page language. */
  titleKey: MessageKey;
  path: string;
  icon: LucideIcon;
  /** Initial language filter of the vocabulary page. */
  lang?: LangFilter;
  /** Whether the page uses the statistics window (last 7/30/90 days); pages that do not use it show no range switch. */
  usesRange: boolean;
};

export type NavGroup = {
  id: string;
  titleKey: MessageKey;
  icon: LucideIcon;
  /** A group with a single page and nothing to expand (such as "Overview") is a direct link. */
  pages: NavPage[];
};

export const NAV: NavGroup[] = [
  {
    id: "overview",
    titleKey: "nav.overview",
    icon: LayoutDashboard,
    pages: [{ id: "overview", titleKey: "nav.overview", path: "/overview", icon: LayoutDashboard, usesRange: true }],
  },
  {
    id: "stats",
    titleKey: "nav.stats",
    icon: ChartColumn,
    pages: [
      { id: "stats-output", titleKey: "nav.stats.output", path: "/stats/output", icon: ScanText, usesRange: true },
      { id: "stats-input", titleKey: "nav.stats.input", path: "/stats/input", icon: Keyboard, usesRange: true },
      { id: "stats-daily", titleKey: "nav.stats.daily", path: "/stats/daily", icon: Table2, usesRange: true },
      { id: "stats-hourly", titleKey: "nav.stats.hourly", path: "/stats/hourly", icon: Clock, usesRange: true },
    ],
  },
  {
    id: "quality",
    titleKey: "nav.quality",
    icon: Gauge,
    pages: [
      { id: "quality-pinyin", titleKey: "nav.quality.pinyin", path: "/quality/pinyin", icon: Gauge, usesRange: true },
      { id: "quality-speech", titleKey: "nav.quality.speech", path: "/quality/speech", icon: Scale, usesRange: true },
    ],
  },
  {
    id: "engines",
    titleKey: "nav.engines",
    icon: Boxes,
    pages: [
      { id: "engines-pinyin", titleKey: "nav.engines.pinyin", path: "/engines/pinyin", icon: Workflow, usesRange: true },
      { id: "engines-speech", titleKey: "nav.engines.speech", path: "/engines/speech", icon: Mic, usesRange: true },
      { id: "engines-selection", titleKey: "nav.engines.selection", path: "/engines/selection", icon: Radar, usesRange: true },
    ],
  },
  {
    id: "vocab",
    titleKey: "nav.vocab",
    icon: BookA,
    pages: [
      { id: "vocab-all", titleKey: "nav.vocab.all", path: "/vocabulary", icon: BookA, lang: "all", usesRange: false },
      { id: "vocab-zh", titleKey: "nav.vocab.zh", path: "/vocabulary/zh", icon: BookA, lang: "zh", usesRange: false },
      { id: "vocab-en", titleKey: "nav.vocab.en", path: "/vocabulary/en", icon: BookA, lang: "en", usesRange: false },
    ],
  },
  {
    id: "utterances",
    titleKey: "nav.utterances",
    icon: AudioLines,
    pages: [{ id: "utterances", titleKey: "nav.utterances", path: "/utterances", icon: AudioLines, usesRange: false }],
  },
  {
    id: "status",
    titleKey: "nav.status",
    icon: Activity,
    pages: [{ id: "status", titleKey: "nav.status", path: "/status", icon: Activity, usesRange: false }],
  },
];

export const DEFAULT_PAGE: NavPage = NAV[0]!.pages[0]!;

const ALL_PAGES = NAV.flatMap((group) => group.pages.map((page) => ({ group, page })));

export function hrefOf(page: NavPage): string {
  return `#${page.path}`;
}

/** Finds the page from `location.hash`; an empty or mistyped hash falls back to the overview. */
export function resolvePage(hash: string): { group: NavGroup; page: NavPage } {
  const path = hash.replace(/^#/, "").replace(/\/+$/, "") || DEFAULT_PAGE.path;
  return ALL_PAGES.find((entry) => entry.page.path === path) ?? { group: NAV[0]!, page: DEFAULT_PAGE };
}

/** Whether a group is a "direct" single page (drawn as a link in the menu, not as an expandable group). */
export function isLeafGroup(group: NavGroup): boolean {
  return group.pages.length === 1;
}
