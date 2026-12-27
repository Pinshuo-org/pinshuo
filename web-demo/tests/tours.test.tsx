/**
 * Walks every tour against the real pages: each step's `data-tour` target must appear, and each action must work.
 * A renamed element fails here instead of stopping a visitor's tour.
 */
import { readFileSync } from "node:fs";
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { demoTours, FLOWS } from "../src/tours";
import { parseDict } from "../src/pinyin/engine";
import { App } from "../src/ui/App";

const dict = parseDict(readFileSync("public/pinyin.txt", "utf8"));
const find = (name: string) => document.querySelector<HTMLElement>(`[data-tour="${name}"]`);

beforeAll(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("playground tours", () => {
  it.each(FLOWS.filter((flow) => flow.page === "playground").map((flow) => [flow.id, flow] as const))("%s", async (_, flow) => {
    vi.useFakeTimers();
    render(<App initialLocale="zh" initialDict={dict} />);
    // The tour holds the countdown, as it does in the browser.
    document.body.classList.add("driver-active");
    for (const step of flow.steps) {
      // A visitor reads the popover before going on.
      await act(() => vi.advanceTimersByTimeAsync(4000));
      const target = find(step.target);
      expect(target, `${flow.id}: ${step.target}`).not.toBeNull();
      if (step.act) await act(async () => target!.click());
    }
    await act(() => vi.advanceTimersByTimeAsync(4000));
    document.body.classList.remove("driver-active");
  });

  it("ends each tour with the expected text", async () => {
    vi.useFakeTimers();
    const view = render(<App initialLocale="en" initialDict={dict} />);
    const editor = view.getByRole("textbox") as HTMLTextAreaElement;
    const run = async (...names: string[]) => {
      for (const name of names) {
        await act(async () => find(name)!.click());
        await act(() => vi.advanceTimersByTimeAsync(4000));
      }
    };
    await run("sample-nihao", "candidate-0", "sample-sentence", "candidate-0");
    expect(editor.value).toBe("你好今天天气很好");
    await run("sample-differ", "choice-0");
    expect(editor.value).toContain("这个接口的延迟");
    await run("toolbar-translate", "sample-agree");
    expect(editor.value).toContain("take a walk in the park");
  });

  it("commits a majority when the countdown ends", async () => {
    vi.useFakeTimers();
    const view = render(<App initialLocale="zh" initialDict={dict} />);
    await act(async () => find("sample-majority")!.click());
    // One second at a time: each countdown step is a render of its own.
    for (let second = 0; second < 10; second++) await act(() => vi.advanceTimersByTimeAsync(1000));
    expect((view.getByRole("textbox") as HTMLTextAreaElement).value).toContain("周报");
  });
});

describe("tour list", () => {
  it("has a title and every step in both languages", () => {
    for (const locale of ["zh", "en"] as const) {
      for (const tour of demoTours(locale)) {
        expect(tour.title).not.toBe("");
        for (const step of tour.steps) expect(step.body).not.toBe("");
      }
    }
  });
});

describe("records tour", () => {
  it("finds every panel of the records center", async () => {
    Object.defineProperty(window, "matchMedia", { configurable: true, value: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }) });
    window.ResizeObserver ??= class {
      observe() {}
      unobserve() {}
      disconnect() {}
    };
    window.scrollTo = () => {};
    document.body.innerHTML = '<div id="root"></div>';
    await act(async () => void (await import("../src/records/main")));
    const { markPanels } = await import("../src/records/main");
    for (const step of FLOWS.find((flow) => flow.page === "records")!.steps) {
      await vi.waitFor(() => {
        markPanels();
        expect(find(step.target), step.target).not.toBeNull();
      });
    }
  });
});
