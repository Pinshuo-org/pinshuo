// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Utterance } from "./api";
import { UtterancesPage, formatBytes } from "./UtterancesPage";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const speech: Utterance = {
  id: "20261219T203136Z-a48fc178",
  time_ms: 1_800_000_000_000,
  kind: "speech",
  selection: "human_confirm",
  text: "今天天气很好",
  chosen_engines: ["doubao"],
  lanes: [
    { engine: "doubao", text: "今天天气很好", answered_ms: 500 },
    { engine: "sogou", text: "今天天气很号", answered_ms: 700 },
  ],
  hold_ms: 4800,
  wait_ms: 900,
  undone: false,
  rechosen: true,
  miss_kind: null,
  miss_engines: [],
  audio: { bytes: 5120, duration_ms: 4800 },
};
const miss: Utterance = { ...speech, id: "20261219T203144Z-5c415da8", kind: "miss", selection: null, text: "", lanes: [], chosen_engines: [], rechosen: false, miss_kind: "no_speech", audio: null };

const answer = (status: number, body: unknown) => vi.stubGlobal("fetch", vi.fn(async () => new Response(JSON.stringify(body), { status })));

describe("UtterancesPage", () => {
  it("lists text, what each engine heard, and a player only where there is audio", async () => {
    answer(200, { enabled: true, total: 2, with_audio: 1, audio_bytes: 5120, items: [miss, speech] });
    render(<UtterancesPage />);
    await screen.findByText("今天天气很好", { selector: ".utt-text" });
    expect(screen.getByText(/2 utterances · 1 with audio · 5.0 KiB/)).toBeTruthy();
    const players = document.querySelectorAll("audio");
    expect(players).toHaveLength(1);
    expect(players[0]!.getAttribute("src")).toBe("/api/utterances/20261219T203136Z-a48fc178/audio");
    expect(players[0]!.getAttribute("preload")).toBe("none");
    expect(screen.getByText("今天天气很号")).toBeTruthy();
    expect(screen.getByText("re-chosen")).toBeTruthy();
    expect(screen.getByText("Nothing heard")).toBeTruthy();
    expect(screen.getAllByText(/No audio:/)).toHaveLength(1);
  });

  it("pauses the other players when one starts", async () => {
    answer(200, { enabled: true, total: 2, with_audio: 2, audio_bytes: 1, items: [speech, { ...speech, id: "20261219T203150Z-00000000" }] });
    render(<UtterancesPage />);
    await waitFor(() => expect(document.querySelectorAll("audio")).toHaveLength(2));
    const [a, b] = [...document.querySelectorAll("audio")] as HTMLAudioElement[];
    const pause = vi.fn();
    b!.pause = pause;
    a!.pause = vi.fn();
    fireEvent.play(a!);
    expect(pause).toHaveBeenCalledTimes(1);
    expect(a!.pause).not.toHaveBeenCalled();
  });

  it("explains a failure, a disabled store and an empty list", async () => {
    answer(500, { error: "x" });
    const first = render(<UtterancesPage />);
    expect((await screen.findByText(/Failed to load utterances/)).className).toContain("notice");
    first.unmount();

    answer(200, { enabled: false });
    const second = render(<UtterancesPage />);
    await screen.findByText(/Audio retention is not mounted/);
    second.unmount();

    answer(200, { enabled: true, total: 0, with_audio: 0, audio_bytes: 0, items: [] });
    render(<UtterancesPage />);
    await screen.findByText(/No utterances with an id yet/);
  });

  it("formats sizes", () => {
    expect([formatBytes(900), formatBytes(2048), formatBytes(3 * 1024 * 1024)]).toEqual(["900 B", "2.0 KiB", "3.0 MiB"]);
  });
});
