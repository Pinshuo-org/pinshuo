import type { LucideIcon } from "lucide-react";
import { Activity, BookA, Boxes, ChartColumn, LayoutDashboard, Mic, Radar, ScanText, Table2, Keyboard, Workflow } from "lucide-react";
import type { LangFilter } from "./api";

/**
 * 记录中心的菜单树:两级(分组 → 页面),分组也可以是直达的单页。
 * 路由用 hash(`#/stats/daily`):页面是静态外壳加 PWA,不依赖服务端回退,开发服务器上也一样。
 * 新增页面只改这里和 App.tsx 的 `PageView`。
 */
export type PageId =
  | "overview"
  | "stats-output"
  | "stats-input"
  | "stats-daily"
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
  /** 词汇页的初始语言筛选。 */
  lang?: LangFilter;
  /** 页面用不用统计窗口(近 7/30/90 天);不用的页面不显示范围切换。 */
  usesRange: boolean;
};

export type NavGroup = {
  id: string;
  title: string;
  icon: LucideIcon;
  /** 只有一个页面且不需要展开的分组(如"概览")直接是个链接。 */
  pages: NavPage[];
};

export const NAV: NavGroup[] = [
  {
    id: "overview",
    title: "概览",
    icon: LayoutDashboard,
    pages: [{ id: "overview", title: "概览", path: "/overview", icon: LayoutDashboard, usesRange: true }],
  },
  {
    id: "stats",
    title: "输入输出统计",
    icon: ChartColumn,
    pages: [
      { id: "stats-output", title: "每日输出", path: "/stats/output", icon: ScanText, usesRange: true },
      { id: "stats-input", title: "每日输入", path: "/stats/input", icon: Keyboard, usesRange: true },
      { id: "stats-daily", title: "按天明细", path: "/stats/daily", icon: Table2, usesRange: true },
    ],
  },
  {
    id: "engines",
    title: "引擎表现",
    icon: Boxes,
    pages: [
      { id: "engines-pinyin", title: "拼音候选来源", path: "/engines/pinyin", icon: Workflow, usesRange: true },
      { id: "engines-speech", title: "语音被选引擎", path: "/engines/speech", icon: Mic, usesRange: true },
      { id: "engines-selection", title: "语音选定方式", path: "/engines/selection", icon: Radar, usesRange: true },
    ],
  },
  {
    id: "vocab",
    title: "词汇统计",
    icon: BookA,
    pages: [
      { id: "vocab-all", title: "全部词汇", path: "/vocabulary", icon: BookA, lang: "all", usesRange: false },
      { id: "vocab-zh", title: "中文词汇", path: "/vocabulary/zh", icon: BookA, lang: "zh", usesRange: false },
      { id: "vocab-en", title: "英文词汇", path: "/vocabulary/en", icon: BookA, lang: "en", usesRange: false },
    ],
  },
  {
    id: "status",
    title: "数据状态",
    icon: Activity,
    pages: [{ id: "status", title: "数据状态", path: "/status", icon: Activity, usesRange: false }],
  },
];

export const DEFAULT_PAGE: NavPage = NAV[0]!.pages[0]!;

const ALL_PAGES = NAV.flatMap((group) => group.pages.map((page) => ({ group, page })));

export function hrefOf(page: NavPage): string {
  return `#${page.path}`;
}

/** 从 `location.hash` 找页面;空的、写错的都回到概览。 */
export function resolvePage(hash: string): { group: NavGroup; page: NavPage } {
  const path = hash.replace(/^#/, "").replace(/\/+$/, "") || DEFAULT_PAGE.path;
  return ALL_PAGES.find((entry) => entry.page.path === path) ?? { group: NAV[0]!, page: DEFAULT_PAGE };
}

/** 分组是不是"直达"的单页(菜单里画成链接,不画成可展开的分组)。 */
export function isLeafGroup(group: NavGroup): boolean {
  return group.pages.length === 1 && group.pages[0]!.title === group.title;
}
