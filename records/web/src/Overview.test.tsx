// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Day, Hourly, PinyinQuality, Snapshot, SpeechReport, Status } from "./api";
import { dailyDelta, Overview } from "./Overview";

const day = (date: string, chars: number): Day => ({
  date,
  input_letters: chars * 2,
  speech_segments: chars > 0 ? 2 : 0,
  output_chars: chars,
  pinyin: { decisions: chars > 0 ? 10 : 0, letters: chars * 2, chars: Math.round(chars * 0.6), first_choice: 8, from_lexicon: 0, undone: 0 },
  speech: { decisions: chars > 0 ? 2 : 0, chars: Math.round(chars * 0.4), human_confirm: 1, auto_agreed: 1, auto_countdown: 0, pick_lane: 0, single_engine: 0, rechosen: 0, deliberation_ms_total: 2000, undone: 0 },
});

const status = (over: Partial<Status> = {}): Status => ({
  files: 3, decisions: 40, rows: 41, skipped_lines: 0, boot_changes: 0, gaps: 0, missed_events: 0, first_ms: 1, last_ms: Date.now() - 5 * 60_000, ...over,
});

const snapshot = (days: Day[], st: Status = status()): Snapshot => {
  const { date: _date, ...totals } = days[days.length - 1]!;
  const output = days.reduce((n, d) => n + d.output_chars, 0);
  return {
    days,
    status: st,
    summary: {
      from: days[0]!.date, to: days[days.length - 1]!.date, days: days.length, active_days: days.filter((d) => d.output_chars > 0).length,
      totals: { ...totals, output_chars: output }, pinyin_sources: {}, speech_engines: {},
    },
  };
};

const tally = (decisions: number, first_choice: number, undone: number) => ({ decisions, first_choice, undone });
const quality: PinyinQuality = {
  from: "a", to: "b", days: 3, decisions: 20, first_choice: 15, undone: 1,
  ranks: { r0: 15, r1_2: 4, r3_4: 1, r5_9: 0, r10_plus: 0 }, mrr: 0.9,
  lexicon: tally(2, 2, 0), non_lexicon: tally(18, 13, 1), by_source: {}, by_backends: {}, by_length: [],
  by_input: { candidate_list: tally(20, 15, 1), segments: tally(0, 0, 0) },
};
const engine = (over = {}) => ({
  lanes: 30, empty: 0, human_cards: 25, human_won: 20, majority_cases: 20, majority_agree: 18, no_speech: 0, failed: 0, timeout: 0, blank: 0, pending: 0,
  answered: { count: 10, p50_ms: 1200, p90_ms: 2500 }, chosen: 28, undone: 2, ...over,
});
const speech: SpeechReport = {
  from: "a", to: "b", days: 3, decisions: 30, undone: 3, comparable: 30, unanimous: 12, contested: 18, human: 18, with_majority: 18, overrode_majority: 2,
  no_speech: 1, all_failed: 0, cancelled: 0, partial: 0, hold: { count: 0, p50_ms: 0, p90_ms: 0 }, wait: { count: 0, p50_ms: 0, p90_ms: 0 },
  engines: { azure: engine(), funasr: engine({ human_cards: 0, human_won: 0, answered: { count: 0, p50_ms: 0, p90_ms: 0 } }) },
};
const hourly = (peakHour: number): Hourly => ({
  from: "a", to: "b", days: 3,
  hours: Array.from({ length: 24 }, (_, hour) => ({ hour, pinyin_decisions: hour === peakHour ? 9 : 1, speech_decisions: 0, output_chars: hour === peakHour ? 300 : 10 })),
});

function mockReports(over: { quality?: unknown; speech?: unknown; hourly?: unknown; failHourly?: boolean } = {}) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string) => {
      if (url.startsWith("/api/stats/hourly") && over.failHourly) return new Response("", { status: 500 });
      const body = url.startsWith("/api/stats/quality") ? (over.quality ?? quality) : url.startsWith("/api/stats/speech") ? (over.speech ?? speech) : (over.hourly ?? hourly(10));
      return new Response(JSON.stringify(body), { status: 200 });
    }),
  );
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const data = () => snapshot([day("2026-12-15", 1000), day("2026-12-16", 2000), day("2026-12-17", 3000)]);

describe("dailyDelta", () => {
  it("compares today with the earlier days that had input", () => {
    expect(dailyDelta([day("a", 1000), day("b", 0), day("c", 3000)])).toEqual({ kind: "up", pct: 200 });
    expect(dailyDelta([day("a", 2000), day("b", 1000)])).toEqual({ kind: "down", pct: 50 });
    expect(dailyDelta([day("a", 2000), day("b", 2050)]).kind).toBe("flat");
  });

  it("says nothing when there is nothing fair to compare with", () => {
    expect(dailyDelta([day("a", 0), day("b", 500)]).kind).toBe("none");
    expect(dailyDelta([day("a", 500), day("b", 0)]).kind).toBe("none"); // no input yet today: not "100% below"
    expect(dailyDelta([]).kind).toBe("none");
  });
});

describe("Overview", () => {
  it("fills every panel from its own report", async () => {
    mockReports();
    render(<Overview data={data()} navigate={vi.fn()} />);
    expect(screen.getByRole("region", { name: "Today's output" }).textContent).toContain("3,000");
    expect(screen.getByText("100% above your daily average")).toBeTruthy(); // 3000 against the 1500 average of the earlier days

    const quality = screen.getByRole("region", { name: "Pinyin quality" });
    await waitFor(() => expect(within(quality).getByText("75.0%")).toBeTruthy());
    expect(within(quality).getByRole("img").getAttribute("aria-label")).toContain("1st 75%");

    const engines = screen.getByRole("region", { name: "Speech engine comparison" });
    await waitFor(() => expect(within(engines).getByRole("list")).toBeTruthy());
    const rows = within(within(engines).getByRole("list")).getAllByRole("listitem");
    expect(rows[0]!.textContent).toContain("azure");
    expect(rows[0]!.textContent).toContain("80.0%"); // 20 of 25 cards picked
    expect(rows[0]!.textContent).toContain("1.2 s"); // median answer time
    expect(rows[1]!.textContent).toContain("funasr");
    expect(rows[1]!.textContent).toContain("no hand-picked cards");
  });
  it("shows how often a voice text was undone at once on the speech panel", async () => {
    mockReports();
    render(<Overview data={data()} navigate={vi.fn()} />);
    const engines = screen.getByRole("region", { name: "Speech engine comparison" });
    await waitFor(() => expect(within(engines).getByText("Voice text undone")).toBeTruthy());
    expect(within(engines).getByText("Voice text undone").closest(".fact")!.textContent).toContain("9.1%"); // 3 of 30 + 3
  });

  it("shows the busiest hour and when the data last changed", async () => {
    mockReports();
    render(<Overview data={data()} navigate={vi.fn()} />);
    const rhythm = screen.getByRole("region", { name: "Hour of the day" });
    await waitFor(() => expect(within(rhythm).getByText("10:00")).toBeTruthy());
    const health = screen.getByRole("region", { name: "Data status" });
    expect(health.textContent).toContain("No gaps found");
    expect(health.textContent).toContain("5 minutes ago");
  });

  it("keeps the other panels when one report fails, and says which failed", async () => {
    mockReports({ failHourly: true });
    render(<Overview data={data()} navigate={vi.fn()} />);
    const rhythm = screen.getByRole("region", { name: "Hour of the day" });
    await waitFor(() => expect(within(rhythm).getByRole("alert")).toBeTruthy());
    expect(within(screen.getByRole("region", { name: "Pinyin quality" })).getByText("75.0%")).toBeTruthy();
  });

  it("explains an empty report instead of drawing zeros", async () => {
    mockReports({ speech: { ...speech, decisions: 0, undone: 0, comparable: 0, no_speech: 0 } });
    render(<Overview data={data()} navigate={vi.fn()} />);
    const engines = screen.getByRole("region", { name: "Speech engine comparison" });
    await waitFor(() => expect(within(engines).getByText(/No speech decisions/)).toBeTruthy());
  });

  it("says so when the records have been silent for over a day, without calling it a gap", () => {
    mockReports();
    render(<Overview data={snapshot([day("2026-12-17", 100)], status({ last_ms: Date.now() - 3 * 86_400_000 }))} navigate={vi.fn()} />);
    const health = screen.getByRole("region", { name: "Data status" });
    expect(health.textContent).toContain("No new events lately");
    expect(health.textContent).toContain("3 days ago");
    expect(health.textContent).not.toContain("Gaps in the data");
  });

  it("flags gaps in the data panel, with the reason", () => {
    mockReports();
    render(<Overview data={snapshot([day("2026-12-17", 100)], status({ gaps: 2, boot_changes: 1, missed_events: 40 }))} navigate={vi.fn()} />);
    const health = screen.getByRole("region", { name: "Data status" });
    expect(health.textContent).toContain("Gaps in the data");
    expect(health.textContent).toContain("Data has gaps");
  });

  it("opens the page behind a panel from its link and from the panel itself, but leaves modified clicks to the browser", async () => {
    mockReports();
    const navigate = vi.fn();
    render(<Overview data={data()} navigate={navigate} />);
    const panel = screen.getByRole("region", { name: "Data status" });

    fireEvent.click(within(panel).getByRole("link", { name: /Details/ }));
    expect(navigate).toHaveBeenLastCalledWith("#/status", panel);

    fireEvent.click(within(panel).getByText("Event files")); // anywhere on the panel
    expect(navigate).toHaveBeenCalledTimes(2);

    fireEvent.click(within(panel).getByRole("link", { name: /Details/ }), { ctrlKey: true });
    expect(navigate).toHaveBeenCalledTimes(2);
  });

  it("reads another day of the trend from the arrow keys", () => {
    mockReports();
    render(<Overview data={data()} navigate={vi.fn()} />);
    const plot = screen.getByRole("group", { name: /Daily output/ });
    expect(screen.getByText(/12-17 · Today/)).toBeTruthy();
    fireEvent.keyDown(plot, { key: "ArrowLeft" });
    expect(screen.getByText(/12-16 · pinyin/i)).toBeTruthy();
    fireEvent.keyDown(plot, { key: "Home" });
    expect(screen.getByText(/12-15 · pinyin/i)).toBeTruthy();
    fireEvent.keyDown(plot, { key: "Escape" });
    expect(screen.getByText(/12-17 · Today/)).toBeTruthy();
  });
});
