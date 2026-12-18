// @vitest-environment jsdom
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import type { Day, Status, Summary } from "./api";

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

function mockApi(days: Day[], st: Status) {
  const { date: _d, ...totals } = days[days.length - 1]!;
  const summary: Summary = { from: days[0]!.date, to: days[days.length - 1]!.date, days: days.length, active_days: 1, totals, pinyin_sources: { wanxiang: 12 }, speech_engines: { azure: 3 } };
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string) => {
      const body = url.startsWith("/api/stats/daily") ? { days } : url.startsWith("/api/stats/summary") ? summary : st;
      return new Response(JSON.stringify(body), { status: 200 });
    }),
  );
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("App", () => {
  it("shows today's output and input, the hit rate and the per-day table", async () => {
    mockApi([counts({ date: "2026-12-16", output_chars: 0 }), counts()], status());
    render(<App />);
    await waitFor(() => expect(screen.getByText("今日输出")).toBeTruthy());
    expect(screen.getByText("拼音 50 · 语音 30")).toBeTruthy();
    expect(screen.getAllByText("75.0%").length).toBeGreaterThan(0); // 15 / 20
    expect(screen.getByText("1.5 秒")).toBeTruthy(); // 3000ms / 2 次人工确认
    expect(screen.getByRole("table")).toBeTruthy();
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
