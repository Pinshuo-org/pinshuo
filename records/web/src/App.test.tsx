// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import type { Day, Hourly, PinyinQuality, SpeechReport, Status, Summary, VocabPage } from "./api";

const counts = (over: Partial<Day> = {}): Day => ({
  date: "2026-12-17",
  input_letters: 120,
  speech_segments: 3,
  output_chars: 80,
  pinyin: { decisions: 20, letters: 120, chars: 50, first_choice: 15, from_lexicon: 2, undone: 1 },
  speech: { decisions: 3, chars: 30, human_confirm: 2, auto_agreed: 1, auto_countdown: 0, pick_lane: 0, single_engine: 0, rechosen: 0, deliberation_ms_total: 3000, undone: 0 },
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

const tally = (decisions: number, first_choice: number, undone: number) => ({ decisions, first_choice, undone });
const quality: PinyinQuality = {
  from: "2026-12-01", to: "2026-12-17", days: 30, decisions: 20, first_choice: 15, undone: 1,
  ranks: { r0: 15, r1_2: 4, r3_4: 1, r5_9: 0, r10_plus: 0 }, mrr: 0.9,
  lexicon: tally(2, 2, 0), non_lexicon: tally(18, 13, 1),
  by_source: { wanxiang: { ...tally(20, 15, 1), sole: 20 } }, by_backends: { "1": tally(20, 15, 1) },
  by_length: [{ label: "5-6", ...tally(20, 15, 1) }],
  by_input: { candidate_list: tally(20, 15, 1), segments: tally(0, 0, 0) },
};
const speechReport: SpeechReport = {
  from: "2026-12-01", to: "2026-12-17", days: 30, decisions: 3, undone: 0, comparable: 3, unanimous: 1, contested: 2, human: 2,
  with_majority: 2, overrode_majority: 0, no_speech: 0, all_failed: 0, cancelled: 0, partial: 0, hold: { count: 0, p50_ms: 0, p90_ms: 0 }, wait: { count: 0, p50_ms: 0, p90_ms: 0 }, engines: { azure: { lanes: 3, empty: 0, human_cards: 2, human_won: 2, majority_cases: 2, majority_agree: 2, no_speech: 0, failed: 0, timeout: 0, blank: 0, pending: 0, answered: { count: 0, p50_ms: 0, p90_ms: 0 }, chosen: 3, undone: 0 } },
};
const hourly: Hourly = {
  from: "2026-12-01", to: "2026-12-17", days: 30,
  hours: Array.from({ length: 24 }, (_, hour) => ({ hour, pinyin_decisions: hour === 8 ? 5 : 0, speech_decisions: 0, output_chars: hour === 8 ? 50 : 0 })),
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
            : url.startsWith("/api/stats/quality")
              ? quality
              : url.startsWith("/api/stats/speech")
                ? speechReport
                : url.startsWith("/api/stats/hourly")
                  ? hourly
                  : st;
      return new Response(JSON.stringify(body), { status: 200 });
    }),
  );
}

beforeEach(() => {
  window.location.hash = "";
  localStorage.clear();
  delete document.documentElement.dataset.theme;
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

// The current page in the breadcrumb also has role=link (shadcn's BreadcrumbPage), so menu links are picked by href.
function menuLink(name: string, href: string): HTMLElement {
  const link = screen.getAllByRole("link", { name }).find((el) => el.getAttribute("href") === href);
  if (!link) throw new Error(`no menu link named ${name} (${href})`);
  return link;
}

function go(hash: string) {
  window.location.hash = hash;
}

describe("App", () => {
  it("shows today's output and input and the hit rate on the overview", async () => {
    mockApi([counts({ date: "2026-12-16", output_chars: 0 }), counts()], status());
    render(<App />);
    await waitFor(() => expect(screen.getByText("Today's output")).toBeTruthy());
    expect(screen.getByText("pinyin 50 · speech 30")).toBeTruthy();
    expect(screen.getAllByText("75.0%").length).toBeGreaterThan(0); // 15 / 20
    expect(screen.getByText("1.5 s")).toBeTruthy(); // 3000ms / 2 manual confirmations
    // The overview holds only the overview: the daily table and vocabulary table are on their own menu pages.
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

    // The menu footer has an "English" language button too, so the page filter is picked from its own group.
    fireEvent.click(within(screen.getByRole("group", { name: "Language filter" })).getByRole("button", { name: "English" }));
    await waitFor(() => {
      const calls = vi.mocked(fetch).mock.calls.map(([u]) => String(u));
      expect(calls.some((u) => u.includes("/api/stats/vocabulary") && u.includes("lang=en"))).toBe(true);
    });

    fireEvent.change(screen.getByRole("searchbox", { name: "Search words" }), { target: { value: "rust" } });
    await waitFor(() => {
      const calls = vi.mocked(fetch).mock.calls.map(([u]) => String(u));
      expect(calls.some((u) => u.includes("/api/stats/vocabulary") && u.includes("q=rust"))).toBe(true);
    });
  });

  it("shows the pinyin quality, speech comparison and hourly pages from their own endpoints", async () => {
    mockApi([counts()], status());
    go("#/quality/pinyin");
    render(<App />);
    await waitFor(() => expect(screen.getByText("Where the chosen word was in the candidate list")).toBeTruthy());
    expect(screen.getByRole("region", { name: "By source backend" }).textContent).toContain("wanxiang");

    go("#/quality/speech");
    await waitFor(() => expect(screen.getByRole("region", { name: "Engine comparison" })).toBeTruthy());

    go("#/stats/hourly");
    await waitFor(() => expect(screen.getByRole("region", { name: "Output by hour of the day" })).toBeTruthy());
    const calls = vi.mocked(fetch).mock.calls.map(([u]) => String(u));
    for (const path of ["/api/stats/quality", "/api/stats/speech", "/api/stats/hourly"]) {
      expect(calls.some((u) => u.startsWith(path) && u.includes("tz_offset_minutes="))).toBe(true);
    }
  });

  it("explains how to get data when there is none", async () => {
    mockApi([counts()], status({ decisions: 0 }));
    render(<App />);
    await waitFor(() => expect(screen.getByText(/No data yet/)).toBeTruthy());
  });

  it("warns about gaps because the totals are then too low", async () => {
    mockApi([counts()], status({ gaps: 2, missed_events: 40 }));
    render(<App />);
    await waitFor(() => expect(screen.getByText(/Data has gaps/)).toBeTruthy());
  });

  it("shows an error when the API is unreachable", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => new Response("", { status: 500 })));
    render(<App />);
    await waitFor(() => expect(screen.getByRole("alert")).toBeTruthy());
  });
});

describe("morphing between the overview and its pages", () => {
  function stubViewTransitions() {
    const seen: Array<{ panel: string; page: string }> = [];
    const named = (selector: string) => (document.querySelector<HTMLElement>(selector)?.style.viewTransitionName ?? "");
    Object.defineProperty(document, "startViewTransition", {
      configurable: true,
      value: (update: () => void) => {
        update();
        seen.push({ panel: named('.panel[data-href="#/quality/pinyin"]'), page: named(".page") });
        return { ready: Promise.resolve(), finished: Promise.resolve() };
      },
    });
    return seen;
  }
  afterEach(() => {
    delete (document as unknown as Record<string, unknown>).startViewTransition;
  });

  it("opens a page from its panel and comes back to that panel from the page's link", async () => {
    const seen = stubViewTransitions();
    mockApi([counts()], status());
    render(<App />);
    const panel = await screen.findByRole("region", { name: "Pinyin quality" });

    fireEvent.click(within(panel).getByRole("link", { name: /Details/ }));
    await waitFor(() => expect(screen.getByRole("heading", { level: 1, name: "Pinyin quality" })).toBeTruthy());
    expect(window.location.hash).toBe("#/quality/pinyin");
    // Forward: the page has taken the name the panel had.
    expect(seen[0]).toEqual({ panel: "", page: "morph" });

    // The link is a plain anchor; the browser changes the hash and the route hook does the rest (jsdom does not follow the click).
    expect(screen.getByRole("link", { name: "Back to overview" }).getAttribute("href")).toBe("#/overview");
    go("#/overview");
    await screen.findByRole("region", { name: "Pinyin quality" });
    // Back: the panel it came from has the name, the page no longer does.
    expect(seen[1]).toEqual({ panel: "morph", page: "" });
  });

  it("offers the way back on every page except the overview", async () => {
    go("#/stats/daily");
    mockApi([counts()], status());
    render(<App />);
    await waitFor(() => expect(screen.getByRole("link", { name: "Back to overview" }).getAttribute("href")).toBe("#/overview"));
    go("#/overview");
    await waitFor(() => expect(screen.queryByRole("link", { name: "Back to overview" })).toBeNull());
  });
});

describe("menu", () => {
  it("lists every group and expands the one that holds the current page", async () => {
    go("#/engines/speech");
    mockApi([counts()], status());
    render(<App />);
    for (const title of ["Overview", "Input and output statistics", "Engine performance", "Vocabulary stats", "Data status"]) {
      expect(screen.getAllByText(title).length).toBeGreaterThan(0);
    }
    // The group holding the current page is expanded and the current page is marked current; other groups stay collapsed, and their sub-pages are not in the document.
    const current = menuLink("Speech engines chosen", "#/engines/speech");
    expect(current.getAttribute("aria-current")).toBe("page");
    expect(screen.queryByRole("link", { name: "Daily output" })).toBeNull();
    await waitFor(() => expect(screen.getByText("Chosen speech engines")).toBeTruthy());
  });

  it("opens a group and goes to a page", async () => {
    mockApi([counts()], status());
    render(<App />);
    fireEvent.click(screen.getByRole("button", { name: "Input and output statistics" }));
    await screen.findByRole("link", { name: "Daily breakdown" });
    expect(menuLink("Daily breakdown", "#/stats/daily")).toBeTruthy();
    go("#/stats/daily");
    await waitFor(() => expect(screen.getAllByRole("table").length).toBe(1));
    expect(menuLink("Daily breakdown", "#/stats/daily").getAttribute("aria-current")).toBe("page");
  });

  it("shows the breadcrumb and hides the range switch on pages that ignore it", async () => {
    go("#/vocabulary/en");
    mockApi([counts()], status());
    render(<App />);
    await waitFor(() => expect(screen.getByRole("navigation", { name: "breadcrumb" })).toBeTruthy());
    const crumbs = screen.getByRole("navigation", { name: "breadcrumb" });
    expect(crumbs.textContent).toContain("Vocabulary stats");
    expect(crumbs.textContent).toContain("English words");
    expect(screen.queryByRole("group", { name: "Statistics range" })).toBeNull();
    // The English words page filters by English as soon as it opens.
    await waitFor(() => {
      const calls = vi.mocked(fetch).mock.calls.map(([u]) => String(u));
      expect(calls.some((u) => u.includes("/api/stats/vocabulary") && u.includes("lang=en"))).toBe(true);
    });
  });

  it("falls back to the overview for an unknown address", async () => {
    go("#/nope");
    mockApi([counts()], status());
    render(<App />);
    await waitFor(() => expect(screen.getByText("Today's output")).toBeTruthy());
  });

  it("still shows the data gap warning on a stats page", async () => {
    go("#/stats/output");
    mockApi([counts()], status({ gaps: 2, missed_events: 40 }));
    render(<App />);
    await waitFor(() => expect(screen.getByText(/Data has gaps/)).toBeTruthy());
  });
});

function setBrowserLanguages(languages: string[]) {
  vi.spyOn(navigator, "languages", "get").mockReturnValue(languages);
}

describe("language", () => {
  afterEach(() => vi.restoreAllMocks());

  it("starts in the browser's language: Chinese for a Chinese browser", async () => {
    setBrowserLanguages(["zh-TW", "en"]);
    mockApi([counts()], status());
    render(<App />);
    await waitFor(() => expect(screen.getByText("今日输出")).toBeTruthy());
    expect(document.documentElement.lang).toBe("zh-CN");
    expect(document.title).toBe("概览 · 拼说记录中心");
  });

  it("falls back to English for a browser language that is neither", async () => {
    setBrowserLanguages(["fr-FR"]);
    mockApi([counts()], status());
    render(<App />);
    await waitFor(() => expect(screen.getByText("Today's output")).toBeTruthy());
    expect(document.documentElement.lang).toBe("en");
  });

  it("switches at once, keeps the page, and remembers the choice", async () => {
    go("#/stats/daily");
    mockApi([counts()], status());
    const first = render(<App />);
    await waitFor(() => expect(screen.getAllByRole("table").length).toBe(1));
    expect(screen.getAllByText("Daily breakdown").length).toBeGreaterThan(0);

    fireEvent.click(within(screen.getByRole("group", { name: "Language" })).getByRole("button", { name: "简体中文" }));
    await waitFor(() => expect(screen.getAllByText("按天明细").length).toBeGreaterThan(0));
    expect(screen.getAllByRole("table").length).toBe(1); // same page, data not reloaded away
    expect(screen.getByRole("columnheader", { name: "日期" })).toBeTruthy();
    expect(document.documentElement.lang).toBe("zh-CN");
    expect(localStorage.getItem("pinshuo-records.locale")).toBe("zh");

    // A stored choice beats the browser's language on the next visit.
    first.unmount();
    setBrowserLanguages(["en-US"]);
    render(<App />);
    await waitFor(() => expect(screen.getAllByText("按天明细").length).toBeGreaterThan(0));
  });

  it("translates the pages that load their own reports", async () => {
    localStorage.setItem("pinshuo-records.locale", "zh");
    go("#/quality/pinyin");
    mockApi([counts()], status());
    render(<App />);
    await waitFor(() => expect(screen.getByText("选中的词在候选列表中的位置")).toBeTruthy());
    expect(screen.getByRole("region", { name: "按来源后端" }).textContent).toContain("wanxiang");
  });
});

describe("theme", () => {
  it("follows the system by default and shows that choice as pressed", async () => {
    mockApi([counts()], status());
    render(<App />);
    await waitFor(() => expect(screen.getByText("Today's output")).toBeTruthy());
    expect(document.documentElement.dataset.theme).toBe("light"); // the test matchMedia reports no dark preference
    const group = within(screen.getByRole("group", { name: "Theme" }));
    expect(group.getByRole("button", { name: "System" }).getAttribute("aria-pressed")).toBe("true");
  });

  it("applies a manual choice, remembers it, and lets go of it on System", async () => {
    mockApi([counts()], status());
    render(<App />);
    const group = () => within(screen.getByRole("group", { name: "Theme" }));
    fireEvent.click(group().getByRole("button", { name: "Dark" }));
    await waitFor(() => expect(document.documentElement.dataset.theme).toBe("dark"));
    expect(localStorage.getItem("pinshuo-records.theme")).toBe("dark");
    expect(group().getByRole("button", { name: "Dark" }).getAttribute("aria-pressed")).toBe("true");
    // One browser color, matching the chosen theme, whatever the system prefers.
    expect(document.querySelectorAll('meta[name="theme-color"]').length).toBeLessThanOrEqual(1);

    fireEvent.click(group().getByRole("button", { name: "System" }));
    await waitFor(() => expect(document.documentElement.dataset.theme).toBe("light"));
    expect(localStorage.getItem("pinshuo-records.theme")).toBeNull();
  });

  it("restores a stored choice on the next visit", async () => {
    localStorage.setItem("pinshuo-records.theme", "dark");
    mockApi([counts()], status());
    render(<App />);
    await waitFor(() => expect(document.documentElement.dataset.theme).toBe("dark"));
  });
});
