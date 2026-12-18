// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import type { Day, Status, Summary, VocabPage } from "./api";

const counts = (over: Partial<Day> = {}): Day => ({
  date: "2026-12-17",
  input_letters: 120,
  speech_segments: 3,
  output_chars: 80,
  pinyin: { decisions: 20, letters: 120, chars: 50, first_choice: 15, from_lexicon: 2, undone: 1 },
  speech: { decisions: 3, chars: 30, human_confirm: 2, auto_agreed: 1, auto_countdown: 0, pick_lane: 0, single_engine: 0, rechosen: 0, deliberation_ms_total: 3000 },
  ...over,
});

const status = (over: Partial<Status> = {}): Status => ({
  files: 1, decisions: 23, rows: 24, skipped_lines: 0, boot_changes: 0, gaps: 0, missed_events: 0, first_ms: 1, last_ms: 1_700_000_000_000, ...over,
});

const defaultVocab: VocabPage = {
  total_words: 2,
  total_occurrences: 15,
  matched_words: 2,
  matched_occurrences: 15,
  offset: 0,
  limit: 100,
  items: [
    { word: "拼说", count: 10, pinyin: 7, speech: 3, lang: "zh" },
    { word: "rust", count: 5, pinyin: 2, speech: 3, lang: "en" },
  ],
};

function mockApi(days: Day[], st: Status, vocab: VocabPage = defaultVocab) {
  const { date: _d, ...totals } = days[days.length - 1]!;
  const summary: Summary = { from: days[0]!.date, to: days[days.length - 1]!.date, days: days.length, active_days: 1, totals, pinyin_sources: { wanxiang: 12 }, speech_engines: { azure: 3 } };
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string) => {
      const body = url.startsWith("/api/stats/daily")
        ? { days }
        : url.startsWith("/api/stats/summary")
          ? summary
          : url.startsWith("/api/stats/vocabulary")
            ? vocab
            : st;
      return new Response(JSON.stringify(body), { status: 200 });
    }),
  );
}

beforeEach(() => {
  window.location.hash = "";
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

// 面包屑里的当前页也带 role=link(shadcn 的 BreadcrumbPage),所以菜单里的链接按 href 取。
function menuLink(name: string, href: string): HTMLElement {
  const link = screen.getAllByRole("link", { name }).find((el) => el.getAttribute("href") === href);
  if (!link) throw new Error(`菜单里没有 ${name} (${href})`);
  return link;
}

function go(hash: string) {
  window.location.hash = hash;
}

describe("App", () => {
  it("shows today's output and input and the hit rate on the overview", async () => {
    mockApi([counts({ date: "2026-12-16", output_chars: 0 }), counts()], status());
    render(<App />);
    await waitFor(() => expect(screen.getByText("今日输出")).toBeTruthy());
    expect(screen.getByText("拼音 50 · 语音 30")).toBeTruthy();
    expect(screen.getAllByText("75.0%").length).toBeGreaterThan(0); // 15 / 20
    expect(screen.getByText("1.5 秒")).toBeTruthy(); // 3000ms / 2 次人工确认
    // 概览只放概览:明细表和词汇表在各自的菜单页里。
    expect(screen.queryByRole("table")).toBeNull();
  });

  it("shows the per-day table on its own page", async () => {
    go("#/stats/daily");
    mockApi([counts({ date: "2026-12-16", output_chars: 0 }), counts()], status());
    render(<App />);
    await waitFor(() => expect(screen.getAllByRole("table").length).toBe(1));
    expect(screen.getByText("2026-12-16")).toBeTruthy();
  });

  it("shows the vocabulary table on the vocabulary page", async () => {
    go("#/vocabulary");
    mockApi([counts()], status());
    render(<App />);
    await waitFor(() => expect(screen.getByText("拼说")).toBeTruthy());
    expect(screen.getByText("rust")).toBeTruthy();
  });

  it("supports searching and language filtering in vocabulary stats", async () => {
    go("#/vocabulary");
    mockApi([counts()], status());
    render(<App />);
    await waitFor(() => expect(screen.getByText("拼说")).toBeTruthy());

    fireEvent.click(screen.getByRole("button", { name: "英文" }));
    await waitFor(() => {
      const calls = vi.mocked(fetch).mock.calls.map(([u]) => String(u));
      expect(calls.some((u) => u.includes("/api/stats/vocabulary") && u.includes("lang=en"))).toBe(true);
    });

    fireEvent.change(screen.getByRole("searchbox", { name: "搜索词汇" }), { target: { value: "rust" } });
    await waitFor(() => {
      const calls = vi.mocked(fetch).mock.calls.map(([u]) => String(u));
      expect(calls.some((u) => u.includes("/api/stats/vocabulary") && u.includes("q=rust"))).toBe(true);
    });
  });

  it("explains how to get data when there is none", async () => {
    mockApi([counts()], status({ decisions: 0 }));
    render(<App />);
    await waitFor(() => expect(screen.getByText(/还没有数据/)).toBeTruthy());
  });

  it("warns about gaps because the totals are then too low", async () => {
    mockApi([counts()], status({ gaps: 2, missed_events: 40 }));
    render(<App />);
    await waitFor(() => expect(screen.getByText(/数据有断档/)).toBeTruthy());
  });

  it("shows an error when the API is unreachable", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => new Response("", { status: 500 })));
    render(<App />);
    await waitFor(() => expect(screen.getByRole("alert")).toBeTruthy());
  });
});

describe("menu", () => {
  it("lists every group and expands the one that holds the current page", async () => {
    go("#/engines/speech");
    mockApi([counts()], status());
    render(<App />);
    for (const title of ["概览", "输入输出统计", "引擎表现", "词汇统计", "数据状态"]) {
      expect(screen.getAllByText(title).length).toBeGreaterThan(0);
    }
    // 当前页所在分组展开,当前页被标成 current;别的分组收着,子页面不在文档里。
    const current = menuLink("语音被选引擎", "#/engines/speech");
    expect(current.getAttribute("aria-current")).toBe("page");
    expect(screen.queryByRole("link", { name: "每日输出" })).toBeNull();
    await waitFor(() => expect(screen.getByText("语音被选中的引擎")).toBeTruthy());
  });

  it("opens a group and goes to a page", async () => {
    mockApi([counts()], status());
    render(<App />);
    fireEvent.click(screen.getByRole("button", { name: "输入输出统计" }));
    await screen.findByRole("link", { name: "按天明细" });
    expect(menuLink("按天明细", "#/stats/daily")).toBeTruthy();
    go("#/stats/daily");
    await waitFor(() => expect(screen.getAllByRole("table").length).toBe(1));
    expect(menuLink("按天明细", "#/stats/daily").getAttribute("aria-current")).toBe("page");
  });

  it("shows the breadcrumb and hides the range switch on pages that ignore it", async () => {
    go("#/vocabulary/en");
    mockApi([counts()], status());
    render(<App />);
    await waitFor(() => expect(screen.getByRole("navigation", { name: "breadcrumb" })).toBeTruthy());
    const crumbs = screen.getByRole("navigation", { name: "breadcrumb" });
    expect(crumbs.textContent).toContain("词汇统计");
    expect(crumbs.textContent).toContain("英文词汇");
    expect(screen.queryByRole("group", { name: "统计范围" })).toBeNull();
    // 英文词汇页一进来就按英文筛。
    await waitFor(() => {
      const calls = vi.mocked(fetch).mock.calls.map(([u]) => String(u));
      expect(calls.some((u) => u.includes("/api/stats/vocabulary") && u.includes("lang=en"))).toBe(true);
    });
  });

  it("falls back to the overview for an unknown address", async () => {
    go("#/nope");
    mockApi([counts()], status());
    render(<App />);
    await waitFor(() => expect(screen.getByText("今日输出")).toBeTruthy());
  });

  it("still shows the data gap warning on a stats page", async () => {
    go("#/stats/output");
    mockApi([counts()], status({ gaps: 2, missed_events: 40 }));
    render(<App />);
    await waitFor(() => expect(screen.getByText(/数据有断档/)).toBeTruthy());
  });
});
