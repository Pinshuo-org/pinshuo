import { describe, expect, it } from "vitest";
import type { EngineReport, PinyinQuality } from "./api";
import { makeT } from "./i18n";
import { engineUndoRate, isStale, MIN_HUMAN_CARDS, qualityHints, recommendEngine, speechUndoRate, STALE_AFTER_MS, undoRate } from "./insights";

const t = makeT("en");

const engine = (over: Partial<EngineReport> = {}): EngineReport => ({ lanes: 100, empty: 0, human_cards: 30, human_won: 15, majority_cases: 50, majority_agree: 40, no_speech: 0, failed: 0, timeout: 0, blank: 0, pending: 0, answered: { count: 0, p50_ms: 0, p90_ms: 0 }, chosen: 0, undone: 0, ...over });

const tally = (decisions: number, first_choice: number, undone: number) => ({ decisions, first_choice, undone });

function quality(over: Partial<PinyinQuality> = {}): PinyinQuality {
  return {
    from: "2026-12-01",
    to: "2026-12-30",
    days: 30,
    decisions: 200,
    first_choice: 160,
    undone: 10,
    ranks: { r0: 160, r1_2: 30, r3_4: 6, r5_9: 3, r10_plus: 1 },
    mrr: 0.9,
    lexicon: tally(20, 18, 1),
    non_lexicon: tally(180, 142, 9),
    by_source: {},
    by_backends: {},
    by_length: [],
    by_input: { candidate_list: tally(200, 160, 10), segments: tally(0, 0, 0) },
    ...over,
  };
}

describe("speech undo rates", () => {
  it("count undone texts against all texts that went in, and are empty without any", () => {
    expect(speechUndoRate({ decisions: 9, undone: 1 })).toBeCloseTo(0.1);
    expect(speechUndoRate({ decisions: 0, undone: 0 })).toBeNull();
    expect(speechUndoRate({ decisions: 0, undone: 2 })).toBe(1);
    expect(engineUndoRate({ chosen: 30, undone: 10 })).toBeCloseTo(0.25);
    expect(engineUndoRate({ chosen: 0, undone: 0 })).toBeNull();
  });
});

describe("undoRate", () => {
  it("counts undone selections against all attempts and is empty without any", () => {
    expect(undoRate(tally(9, 5, 1))).toBeCloseTo(0.1);
    expect(undoRate(tally(0, 0, 0))).toBeNull();
  });
});

describe("recommendEngine", () => {
  it("picks the engine people chose most often, among engines with enough hand-decided cards", () => {
    const rec = recommendEngine({
      a: engine({ human_cards: 40, human_won: 10 }),
      b: engine({ human_cards: 40, human_won: 28 }),
      tiny: engine({ human_cards: 3, human_won: 3 }),
    });
    expect(rec).toMatchObject({ kind: "engine", engine: "b", cards: 40 });
    expect(rec.kind === "engine" && rec.runnerUp?.engine).toBe("a");
  });

  it("asks for more data when no engine has reached the minimum", () => {
    const rec = recommendEngine({ a: engine({ human_cards: MIN_HUMAN_CARDS - 1 }), b: engine({ human_cards: 2 }) });
    expect(rec).toEqual({ kind: "not-enough-data", cards: MIN_HUMAN_CARDS - 1 });
    expect(recommendEngine({})).toEqual({ kind: "not-enough-data", cards: 0 });
  });

  it("breaks a tie by the larger sample and then by name", () => {
    const rec = recommendEngine({
      b: engine({ human_cards: 20, human_won: 10 }),
      a: engine({ human_cards: 20, human_won: 10 }),
      c: engine({ human_cards: 40, human_won: 20 }),
    });
    expect(rec.kind === "engine" && rec.engine).toBe("c");
  });
});

describe("qualityHints", () => {
  it("says nothing for healthy numbers", () => {
    expect(qualityHints(quality(), t)).toEqual([]);
  });

  it("warns when lexicon words are undone far more often than other words", () => {
    const hints = qualityHints(quality({ lexicon: tally(10, 5, 10), non_lexicon: tally(180, 142, 9) }), t);
    expect(hints).toHaveLength(1);
    expect(hints[0]).toContain("personal lexicon");
  });

  it("does not draw a conclusion from a handful of lexicon words", () => {
    expect(qualityHints(quality({ lexicon: tally(2, 0, 3), non_lexicon: tally(180, 142, 1) }), t)).toEqual([]);
  });

  it("points out many selections beyond the first three candidates", () => {
    const hints = qualityHints(quality({ ranks: { r0: 100, r1_2: 50, r3_4: 30, r5_9: 15, r10_plus: 5 } }), t);
    expect(hints.some((h) => h.includes("first three candidates"))).toBe(true);
  });

  it("names the word length where the first candidate is chosen far less often", () => {
    const hints = qualityHints(
      quality({
        by_length: [
          { label: "1-2", ...tally(100, 90, 2) },
          { label: "11+", ...tally(40, 8, 2) },
        ],
      }),
      t,
    );
    expect(hints.some((h) => h.includes("11+"))).toBe(true);
  });
});

describe("isStale", () => {
  const now = 1_700_000_000_000;
  it("is true only when the newest event is older than the threshold", () => {
    expect(isStale(now - STALE_AFTER_MS + 1000, now)).toBe(false);
    expect(isStale(now - STALE_AFTER_MS - 1000, now)).toBe(true);
  });
  it("does not call a missing newest event stale: no events at all has its own message", () => {
    expect(isStale(null, now)).toBe(false);
  });
});
