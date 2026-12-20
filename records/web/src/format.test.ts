import { describe, expect, it } from "vitest";
import { formatAgo, formatRate, formatSeconds, isActive, shortDate } from "./format";
import type { Counts } from "./api";

const empty = (): Counts => ({
  input_letters: 0,
  speech_segments: 0,
  output_chars: 0,
  pinyin: { decisions: 0, letters: 0, chars: 0, first_choice: 0, from_lexicon: 0, undone: 0 },
  speech: {
    decisions: 0,
    chars: 0,
    human_confirm: 0,
    auto_agreed: 0,
    auto_countdown: 0,
    pick_lane: 0,
    single_engine: 0,
    rechosen: 0,
    deliberation_ms_total: 0,
    undone: 0,
  },
});

describe("format", () => {
  it("rates and durations without samples are a dash, not NaN", () => {
    expect(formatRate(0, 0)).toBe("—");
    expect(formatRate(1, 3)).toBe("33.3%");
    expect(formatSeconds(0, 0)).toBe("—");
    expect(formatSeconds(3000, 2)).toBe("1.5 s");
  });

  it("shortens dates", () => {
    expect(shortDate("2026-12-17")).toBe("12-17");
  });

  it("a day with only undone pinyin still counts as active", () => {
    const c = empty();
    expect(isActive(c)).toBe(false);
    c.pinyin.undone = 1;
    expect(isActive(c)).toBe(true);
  });
});

describe("formatAgo", () => {
  const now = 1_700_000_000_000;
  it("reads in the page language, in the largest fitting unit", () => {
    expect(formatAgo(now - 20_000, now, "en-US")).toBe("now");
    expect(formatAgo(now - 5 * 60_000, now, "en-US")).toBe("5 minutes ago");
    expect(formatAgo(now - 3 * 3_600_000, now, "en-US")).toBe("3 hours ago");
    expect(formatAgo(now - 2 * 86_400_000, now, "en-US")).toBe("2 days ago");
    expect(formatAgo(now - 5 * 60_000, now, "zh-CN")).toBe("5分钟前");
  });
});
