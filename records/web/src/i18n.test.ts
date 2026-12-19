import { describe, expect, it } from "vitest";
import { en } from "./i18n/en";
import { zh } from "./i18n/zh";
import { detectLocale, makeT } from "./i18n";
import { NAV } from "./nav";

const placeholders = (text: string) => [...text.matchAll(/\{(\w+)\}/g)].map((m) => m[1]!).sort();
const tags = (text: string) => [...text.matchAll(/<\/?(\w+)>/g)].map((m) => m[0]).sort();

describe("messages", () => {
  it("has the same keys in both languages", () => {
    expect(Object.keys(zh).sort()).toEqual(Object.keys(en).sort());
  });

  it("uses the same placeholders and rich-text tags in both languages", () => {
    for (const key of Object.keys(en) as Array<keyof typeof en>) {
      expect(placeholders(zh[key]), key).toEqual(placeholders(en[key]));
      expect(tags(zh[key]), key).toEqual(tags(en[key]));
    }
  });

  it("leaves no message empty", () => {
    for (const key of Object.keys(en) as Array<keyof typeof en>) {
      expect(en[key].trim().length, `en ${key}`).toBeGreaterThan(0);
      expect(zh[key].trim().length, `zh ${key}`).toBeGreaterThan(0);
    }
  });

  it("fills placeholders, and leaves an unknown one visible", () => {
    expect(makeT("en")("app.lastDays", { n: 7 })).toBe("Last 7 days");
    expect(makeT("zh")("app.lastDays", { n: 7 })).toBe("近 7 天");
    expect(makeT("en")("app.lastDays")).toBe("Last {n} days");
  });

  it("gives every menu entry a title", () => {
    for (const group of NAV) {
      expect(en[group.titleKey]).toBeTruthy();
      for (const page of group.pages) expect(zh[page.titleKey]).toBeTruthy();
    }
  });
});

describe("detectLocale", () => {
  it("takes the first browser language that is Chinese or English", () => {
    expect(detectLocale(["zh-CN"])).toBe("zh");
    expect(detectLocale(["zh-Hant-TW", "en-US"])).toBe("zh");
    expect(detectLocale(["en-GB", "zh"])).toBe("en");
    expect(detectLocale(["fr", "zh-CN"])).toBe("zh");
  });

  it("falls back to English", () => {
    expect(detectLocale([])).toBe("en");
    expect(detectLocale(["de", "ja"])).toBe("en");
  });
});
