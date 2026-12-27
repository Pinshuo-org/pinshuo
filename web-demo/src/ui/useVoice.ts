/** One dictation at a time: hold, release, the engines answer one after another, then the result is decided. */
import { useCallback, useEffect, useRef, useState } from "react";
import { resolve, SAMPLES, type Resolution, type Sample } from "../ime/voice";

export type VoiceState =
  | { phase: "idle" }
  | { phase: "recording"; sample: Sample; heard: number }
  | { phase: "recognizing"; sample: Sample; answered: number }
  | { phase: "choosing"; sample: Sample; result: Resolution; highlight: number; countdown: number | null }
  | { phase: "agreed"; sample: Sample };

/** A shorter press is a tap: Pinshuo shows nothing and takes nothing. */
const TAP_MS = 150;
const COUNTDOWN = 4;

export function useVoice(onText: (sample: Sample, text: string) => void) {
  const [state, setState] = useState<VoiceState>({ phase: "idle" });
  const current = useRef(state);
  const timers = useRef<number[]>([]);
  const pressedAt = useRef(0);
  const turn = useRef(0);
  const commit = useRef(onText);
  commit.current = onText;

  const set = useCallback((next: VoiceState) => {
    current.current = next;
    setState(next);
  }, []);
  const clear = useCallback(() => {
    for (const timer of timers.current) window.clearTimeout(timer);
    timers.current = [];
  }, []);
  const later = (ms: number, run: () => void) => timers.current.push(window.setTimeout(run, ms));

  const cancel = useCallback(() => {
    clear();
    set({ phase: "idle" });
  }, [clear, set]);

  const accept = useCallback(
    (index?: number) => {
      const now = current.current;
      if (now.phase !== "choosing") return;
      const option = now.result.options[index ?? now.highlight];
      if (!option) return;
      cancel();
      commit.current(now.sample, option.text);
    },
    [cancel],
  );

  const move = useCallback(
    (by: number) => {
      const now = current.current;
      // Looking at another result stops the countdown.
      if (now.phase === "choosing") set({ ...now, highlight: (now.highlight + by + now.result.options.length) % now.result.options.length, countdown: null });
    },
    [set],
  );

  const start = useCallback(
    (sample?: Sample) => {
      if (current.current.phase === "recording") return;
      clear();
      const chosen = sample ?? SAMPLES[turn.current++ % SAMPLES.length]!;
      pressedAt.current = Date.now();
      set({ phase: "recording", sample: chosen, heard: 0 });
      const step = () => {
        const now = current.current;
        if (now.phase !== "recording") return;
        set({ ...now, heard: now.heard + 2 });
        later(150, step);
      };
      later(TAP_MS, step);
    },
    [clear, set],
  );

  const release = useCallback(() => {
    const now = current.current;
    if (now.phase !== "recording") return;
    if (Date.now() - pressedAt.current < TAP_MS) return cancel();
    clear();
    const { sample } = now;
    set({ phase: "recognizing", sample, answered: 0 });
    sample.lanes.forEach((_, i) => later(300 + i * 300, () => set({ phase: "recognizing", sample, answered: i + 1 })));
    later(sample.lanes.length * 300 + 350, () => {
      const result = resolve(sample.lanes);
      if (result.kind === "agree") {
        set({ phase: "agreed", sample });
        commit.current(sample, result.options[0]!.text);
        later(1400, () => set({ phase: "idle" }));
        return;
      }
      set({ phase: "choosing", sample, result, highlight: 0, countdown: result.kind === "majority" ? COUNTDOWN : null });
    });
  }, [cancel, clear, set]);

  /** The sample buttons: the whole hold, scripted. */
  const play = useCallback(
    (sample: Sample) => {
      cancel();
      start(sample);
      later(1500, release);
    },
    [cancel, start, release],
  );

  const countdown = state.phase === "choosing" ? state.countdown : null;
  useEffect(() => {
    if (countdown === null) return;
    const timer = window.setInterval(() => {
      const now = current.current;
      // A guided tour holds the countdown while the visitor reads.
      if (now.phase !== "choosing" || now.countdown === null || document.body.classList.contains("driver-active")) return;
      if (now.countdown <= 1) accept();
      else set({ ...now, countdown: now.countdown - 1 });
    }, 1000);
    return () => window.clearInterval(timer);
  }, [countdown, accept, set]);

  useEffect(() => clear, [clear]);

  return { state, start, release, play, cancel, accept, move };
}
