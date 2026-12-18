import { describe, expect, it } from "vitest";
import { niceMax } from "./BarChart";

describe("niceMax", () => {
  it("rounds up to 1, 2, 5 times a power of ten and never returns 0", () => {
    expect(niceMax(0)).toBe(1);
    expect(niceMax(1)).toBe(1);
    expect(niceMax(3)).toBe(5);
    expect(niceMax(130)).toBe(200);
    expect(niceMax(5001)).toBe(10000);
  });
});
