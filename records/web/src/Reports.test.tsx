// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import type { Hourly, PinyinQuality, SpeechReport } from "./api";
import { HourlyView, PinyinQualityView, SpeechCompareView } from "./Reports";

afterEach(cleanup);

/** The text of the metric card with this label (the same percentage can also appear in a table). */
const tile = (label: string): string => {
  const found = [...document.querySelectorAll(".tile")].find((el) => el.querySelector(".tile-label")?.textContent === label);
  if (!found) throw new Error(`no metric card labelled ${label}`);
  return found.textContent ?? "";
};

const tally = (decisions: number, first_choice: number, undone: number) => ({ decisions, first_choice, undone });

const quality: PinyinQuality = {
  from: "2026-12-01",
  to: "2026-12-30",
  days: 30,
  decisions: 80,
  first_choice: 60,
  undone: 4,
  ranks: { r0: 60, r1_2: 15, r3_4: 3, r5_9: 2, r10_plus: 0 },
  mrr: 0.875,
  lexicon: tally(10, 9, 1),
  non_lexicon: tally(70, 51, 3),
  by_source: { wanxiang: { ...tally(70, 50, 3), sole: 20 }, libime: { ...tally(30, 20, 1), sole: 5 } },
  by_backends: { "2": tally(80, 60, 4) },
  by_length: [{ label: "1-2", ...tally(30, 28, 1) }, { label: "3-4", ...tally(50, 32, 3) }],
  by_input: { candidate_list: tally(80, 60, 4), segments: tally(20, 12, 0) },
};

const follow = (same_letters_first: number, same_letters_lower: number, other_letters: number, speech: number, none: number) => ({
  same_letters_first,
  same_letters_lower,
  other_letters,
  speech,
  none,
});

describe("PinyinQualityView", () => {
  it("splits undone selections by the undone rank and by what followed", () => {
    render(<PinyinQualityView q={{ ...quality, undo_follow_up: { window_ms: 30000, undone_first: follow(0, 2, 1, 0, 0), undone_lower: follow(1, 0, 0, 0, 0) } }} />);
    const table = screen.getByRole("region", { name: "After an undo" });
    const cells = [...table.querySelectorAll("tbody tr")].map((tr) => [...tr.children].map((c) => c.textContent));
    expect(cells).toEqual([
      ["First candidate", "3", "0", "2", "1", "0", "0"],
      ["Lower candidate", "1", "1", "0", "0", "0", "0"],
    ]);
    expect(table.textContent).toContain("30 seconds");
  });

  it("leaves the after-undo table out when nothing was undone or the server does not report it", () => {
    render(<PinyinQualityView q={quality} />);
    expect(screen.queryByRole("region", { name: "After an undo" })).toBeNull();
    cleanup();
    render(<PinyinQualityView q={{ ...quality, undo_follow_up: { window_ms: 30000, undone_first: follow(0, 0, 0, 0, 0), undone_lower: follow(0, 0, 0, 0, 0) } }} />);
    expect(screen.queryByRole("region", { name: "After an undo" })).toBeNull();
  });

  it("shows the headline rates, the rank distribution and the source table", () => {
    render(<PinyinQualityView q={quality} />);
    expect(tile("First-choice hit rate")).toContain("75.0%"); // 60 / 80
    expect(tile("Mean reciprocal rank")).toContain("0.875");
    expect(tile("Undo rate")).toContain("4.8%"); // 4 / 84: panel segments cannot be undone and are not part of the rate
    const input = screen.getByRole("region", { name: "By input path" });
    expect(input.textContent).toContain("Panel segments");
    expect(input.textContent).toContain("20");
    expect(screen.getByText(/how often you kept the default/)).toBeTruthy();
    expect(screen.getByText("Where the chosen word was in the candidate list")).toBeTruthy();
    const table = screen.getByRole("region", { name: "By source backend" });
    expect(table.textContent).toContain("wanxiang");
    expect(table.textContent).toContain("20 (28.6%)"); // exclusive contribution
  });

  it("says so when there is nothing in the window", () => {
    render(<PinyinQualityView q={{ ...quality, decisions: 0, undone: 0, by_input: { candidate_list: tally(0, 0, 0), segments: tally(0, 0, 0) } }} />);
    expect(screen.getByText(/No pinyin selections in the last 30 days/)).toBeTruthy();
  });
});

const speech: SpeechReport = {
  from: "2026-12-01",
  to: "2026-12-30",
  days: 30,
  decisions: 100,
  undone: 12,
  comparable: 80,
  unanimous: 60,
  contested: 20,
  human: 20,
  with_majority: 18,
  overrode_majority: 5,
  no_speech: 4,
  all_failed: 1,
  cancelled: 2,
  partial: 7,
  hold: { count: 100, p50_ms: 3000, p90_ms: 8000 },
  wait: { count: 100, p50_ms: 1200, p90_ms: 3500 },
  engines: {
    azure: { lanes: 100, empty: 2, human_cards: 20, human_won: 14, majority_cases: 70, majority_agree: 63, no_speech: 0, failed: 2, timeout: 0, blank: 0, pending: 0, answered: { count: 98, p50_ms: 900, p90_ms: 2100 }, chosen: 80, undone: 20 },
    funasr: { lanes: 100, empty: 10, human_cards: 20, human_won: 6, majority_cases: 60, majority_agree: 45, no_speech: 5, failed: 5, timeout: 5, blank: 0, pending: 0, answered: { count: 0, p50_ms: 0, p90_ms: 0 }, chosen: 60, undone: 0 },
  },
};

describe("SpeechCompareView", () => {
  it("recommends the engine people picked most often and lists every engine", () => {
    render(<SpeechCompareView r={speech} />);
    expect(tile("Engines agreed")).toContain("75.0%"); // 60 of 80
    const rec = screen.getByRole("region", { name: "Recommendation" });
    expect(rec.textContent).toContain("azure");
    expect(rec.textContent).toContain("70.0%");
    const table = screen.getByRole("region", { name: "Engine comparison" });
    expect(table.textContent).toContain("funasr");
    expect(table.textContent).toContain("30.0%");
    // funasr: 5 failed, 5 timed out and 5 silent out of 115 attempts (100 lanes with text + 15 without); azure: 2 failed out of 102.
    expect(table.textContent).toContain("4.3%");
    expect(table.textContent).toContain("2.0%");
    expect(table.textContent).toContain("0.9 s / 2.1 s"); // azure's answer time
    expect(tile("Key held / waited")).toContain("3.0 s / 8.0 s");
    expect(tile("Utterances with no text")).toContain("7"); // 4 + 1 + 2
  });

  it("splits answer times by how long the key was held, and leaves the table out when the server does not send it", () => {
    const { unmount } = render(<SpeechCompareView r={speech} />);
    expect(screen.queryByRole("region", { name: "Answer time by how long the key was held" })).toBeNull();
    unmount();
    const answered_by_hold = [
      { label: "<5", count: 90, p50_ms: 800, p90_ms: 1500 },
      { label: "5-10", count: 0, p50_ms: 0, p90_ms: 0 },
    ];
    render(<SpeechCompareView r={{ ...speech, engines: { ...speech.engines, azure: { ...speech.engines.azure!, answered_by_hold } } }} />);
    const table = screen.getByRole("region", { name: "Answer time by how long the key was held" });
    expect(table.textContent).toContain("<5 s");
    expect(table.textContent).toContain("0.8 s / 1.5 s (90)");
    expect(table.textContent).toContain("—");
    expect(table.textContent).not.toContain("funasr");
  });

  it("does not recommend from too few hand-decided cards", () => {
    const few = { ...speech, engines: { azure: { ...speech.engines.azure!, human_cards: 5, human_won: 5 } } };
    render(<SpeechCompareView r={few} />);
    expect(screen.getByRole("region", { name: "Recommendation" }).textContent).toContain("Not enough");
  });

  it("explains when there was nothing to compare", () => {
    render(<SpeechCompareView r={{ ...speech, comparable: 0, unanimous: 0, contested: 0 }} />);
    expect(screen.getByText(/nothing to compare/)).toBeTruthy();
  });

  it("shows how often a voice text was undone at once, overall and engine by engine", () => {
    render(<SpeechCompareView r={speech} />);
    expect(tile("Voice text undone")).toContain("10.7%"); // 12 of 100 + 12
    expect(tile("Voice text undone")).toContain("12 of 112");
    const table = screen.getByRole("region", { name: "Engine comparison" });
    expect(table.textContent).toContain("Undo rate");
    const row = (name: string) => screen.getByRole("rowheader", { name }).closest("tr")!.textContent!;
    expect(row("azure")).toContain("20.0%"); // 20 of 80 + 20
    expect(row("funasr")).toContain("0.0%");
  });

  it("still shows the undo rate when there is only one engine to listen to", () => {
    render(<SpeechCompareView r={{ ...speech, comparable: 0, unanimous: 0, contested: 0 }} />);
    expect(tile("Voice text undone")).toContain("10.7%");
  });

  it("says nothing about undoing when nothing was spoken", () => {
    render(<SpeechCompareView r={{ ...speech, decisions: 0, undone: 0, no_speech: 0, all_failed: 0, cancelled: 0, partial: 0 }} />);
    expect(screen.getByText(/No speech decisions/)).toBeTruthy();
  });
});

describe("HourlyView", () => {
  const hours = Array.from({ length: 24 }, (_, hour) => ({ hour, pinyin_decisions: 0, speech_decisions: 0, output_chars: 0 }));
  hours[9] = { hour: 9, pinyin_decisions: 30, speech_decisions: 10, output_chars: 400 };
  hours[21] = { hour: 21, pinyin_decisions: 5, speech_decisions: 0, output_chars: 100 };
  const hourly: Hourly = { from: "2026-12-01", to: "2026-12-30", days: 30, hours };

  it("names the busiest hour and draws 24 bars", () => {
    render(<HourlyView h={hourly} />);
    expect(screen.getByText("09:00")).toBeTruthy();
    expect(screen.getByText(/80\.0% of the period/)).toBeTruthy();
    expect(screen.getByRole("region", { name: "Output by hour of the day" }).querySelectorAll("li")).toHaveLength(24);
  });

  it("says so when there was no output", () => {
    render(<HourlyView h={{ ...hourly, hours: hours.map((x) => ({ ...x, output_chars: 0 })) }} />);
    expect(screen.getByText(/No output in the last 30 days/)).toBeTruthy();
  });
});
