import type { LucideIcon } from "lucide-react";
import { Activity, BookA, Boxes, ChartColumn, Clock, Gauge, LayoutDashboard, Mic, Radar, Scale, ScanText, Table2, Keyboard, Workflow } from "lucide-react";
import type { LangFilter } from "./api";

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
  | "status";

export type NavPage = {
  id: PageId;
  title: string;
  path: string;
  icon: LucideIcon;
  /** Initial language filter of the vocabulary page. */
  lang?: LangFilter;
  /** Whether the page uses the statistics window (last 7/30/90 days); pages that do not use it show no range switch. */
  usesRange: boolean;
};

export type NavGroup = {
  id: string;
  title: string;
  icon: LucideIcon;
  /** A group with a single page and nothing to expand (such as "Overview") is a direct link. */
  pages: NavPage[];
};

export const NAV: NavGroup[] = [
  {
    id: "overview",
    title: "Overview",
    icon: LayoutDashboard,
    pages: [{ id: "overview", title: "Overview", path: "/overview", icon: LayoutDashboard, usesRange: true }],
  },
  {
    id: "stats",
    title: "Input and output statistics",
    icon: ChartColumn,
    pages: [
      { id: "stats-output", title: "Daily output", path: "/stats/output", icon: ScanText, usesRange: true },
      { id: "stats-input", title: "Daily input", path: "/stats/input", icon: Keyboard, usesRange: true },
      { id: "stats-daily", title: "Daily breakdown", path: "/stats/daily", icon: Table2, usesRange: true },
      { id: "stats-hourly", title: "Hour of the day", path: "/stats/hourly", icon: Clock, usesRange: true },
    ],
  },
  {
    id: "quality",
    title: "Quality and comparison",
    icon: Gauge,
    pages: [
      { id: "quality-pinyin", title: "Pinyin quality", path: "/quality/pinyin", icon: Gauge, usesRange: true },
      { id: "quality-speech", title: "Speech engine comparison", path: "/quality/speech", icon: Scale, usesRange: true },
    ],
  },
  {
    id: "engines",
    title: "Engine performance",
    icon: Boxes,
    pages: [
      { id: "engines-pinyin", title: "Pinyin candidate sources", path: "/engines/pinyin", icon: Workflow, usesRange: true },
      { id: "engines-speech", title: "Speech engines chosen", path: "/engines/speech", icon: Mic, usesRange: true },
      { id: "engines-selection", title: "Speech selection modes", path: "/engines/selection", icon: Radar, usesRange: true },
    ],
  },
  {
    id: "vocab",
    title: "Vocabulary stats",
    icon: BookA,
    pages: [
      { id: "vocab-all", title: "All words", path: "/vocabulary", icon: BookA, lang: "all", usesRange: false },
      { id: "vocab-zh", title: "Chinese words", path: "/vocabulary/zh", icon: BookA, lang: "zh", usesRange: false },
      { id: "vocab-en", title: "English words", path: "/vocabulary/en", icon: BookA, lang: "en", usesRange: false },
    ],
  },
  {
    id: "status",
    title: "Data status",
    icon: Activity,
    pages: [{ id: "status", title: "Data status", path: "/status", icon: Activity, usesRange: false }],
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
  return group.pages.length === 1 && group.pages[0]!.title === group.title;
}
