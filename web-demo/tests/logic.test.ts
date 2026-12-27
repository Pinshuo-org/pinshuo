import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { choose, EMPTY, press, type Composition } from "../src/ime/pinyin";
import { differences, resolve, SAMPLES } from "../src/ime/voice";
import { sources } from "../src/ime/multi";
import { decode, parseDict } from "../src/pinyin/engine";
import { respond } from "../src/records/mock";

const dict = parseDict(readFileSync("public/pinyin.txt", "utf8"));
const options = { chinese: true, fullPunctuation: true };

/** Presses the keys one after another and returns the composition and everything committed. */
function type(keys: string[], state: Composition = EMPTY) {
  let committed = "";
  for (const key of keys) {
    const outcome = press(dict, state, key, options);
    state = outcome.next;
    committed += outcome.commit ?? "";
  }
  return { state, committed };
}

describe("decoder", () => {
  it.each([
    ["nihao", "你好", "ni'hao"],
    ["shurufa", "输入法", "shu'ru'fa"],
    ["jintiantianqihenhao", "今天天气很好", "jin'tian'tian'qi'hen'hao"],
    ["xi'an", "西安", "xi'an"],
    ["lvse", "绿色", "lv'se"],
  ])("reads %s as %s", (letters, text, preedit) => {
    const decoded = decode(dict, letters);
    expect(decoded.list[0]!.text).toBe(text);
    expect(decoded.preedit).toBe(preedit);
  });

  it("offers words for an unfinished last syllable", () => {
    expect(decode(dict, "shuruf").list.map((candidate) => candidate.text)).toContain("输入法");
  });

  it("survives letters that are not pinyin", () => {
    expect(decode(dict, "vvv").list).toEqual([]);
    expect(decode(dict, "nihaov").preedit).toBe("ni'hao'v");
  });
});

describe("keys", () => {
  it("commits with space, a digit or Enter", () => {
    expect(type([..."nihao", " "]).committed).toBe("你好");
    expect(type([..."nihao", "1"]).committed).toBe("你好");
    expect(type([..."nihao", "Enter"]).committed).toBe("nihao");
  });

  it("keeps a partial choice until the rest is chosen, and Backspace takes it back", () => {
    const typed = type([..."nihao"]).state;
    const partial = choose(dict, typed, decode(dict, "nihao").list.findIndex((candidate) => candidate.text === "你"));
    expect(partial.commit).toBeUndefined();
    expect(partial.next.letters).toBe("hao");
    expect(type([" "], partial.next).committed).toBe("你好");
    expect(type(["Backspace", "Backspace", "Backspace"], partial.next).state).toEqual({ letters: "ni", picked: [], highlight: 0 });
  });

  it("turns punctuation full width and commits the highlighted candidate before it", () => {
    expect(type([..."nihao", ",", "."]).committed).toBe("你好，。");
    expect(press(dict, EMPTY, ",", { chinese: true, fullPunctuation: false }).handled).toBe(false);
    expect(press(dict, EMPTY, "a", { chinese: false, fullPunctuation: true }).handled).toBe(false);
  });

  it("leaves keys to the page when nothing is being composed", () => {
    for (const key of [" ", "1", "Enter", "Backspace", "Escape"]) expect(press(dict, EMPTY, key, options).handled).toBe(false);
  });
});

describe("voice", () => {
  it("decides each sample the way its name says", () => {
    for (const sample of SAMPLES) expect(resolve(sample.lanes).kind).toBe(sample.id);
  });

  it("marks the characters two results do not share", () => {
    expect(differences("这个接口好", "这个借口好")).toEqual([
      { text: "这个", differs: false },
      { text: "接", differs: true },
      { text: "口好", differs: false },
    ]);
  });

  it("marks engines only for scripted input", () => {
    expect(sources("nihao", "你好", ["你好"])).toEqual([0, 1, 2]);
    expect(sources("zhongguo", "中国", ["中国"])).toBeNull();
  });
});

describe("records API", () => {
  const get = (path: string, query = "") => respond(path, new URLSearchParams(query), Date.UTC(2026, 11, 27, 18)) as never as Record<string, any>;

  it("answers every route the page asks for", () => {
    for (const path of ["/api/stats/daily", "/api/stats/summary", "/api/status", "/api/stats/quality", "/api/stats/speech", "/api/stats/hourly", "/api/stats/vocabulary", "/api/utterances"]) {
      expect(get(path, "days=7"), path).toBeDefined();
    }
    expect(respond("/api/nothing", new URLSearchParams())).toBeUndefined();
  });

  it("adds up", () => {
    const daily = get("/api/stats/daily", "days=30");
    const summary = get("/api/stats/summary", "days=30");
    expect(daily.days).toHaveLength(30);
    expect(daily.days[29].date).toBe("2026-12-27");
    expect(daily.days[29].output_chars).toBeGreaterThan(0);
    expect(summary.totals.output_chars).toBe(daily.days.reduce((n: number, day: { output_chars: number }) => n + day.output_chars, 0));
  });
});
