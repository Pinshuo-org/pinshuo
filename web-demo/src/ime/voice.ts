/**
 * The voice side of the demo. Nothing is recorded or recognized: each sample sentence carries what several engines
 * "heard", and the result is decided the way Pinshuo decides it (all agree, a majority, or the person picks).
 */
export const VOICE_ENGINES = {
  sensevoice: { name: "SenseVoice", color: "#8c9bff" },
  funasr: { name: "FunASR", color: "#7cc23a" },
  qwen: { name: "Qwen", color: "#fb6e94" },
} as const;

export type EngineId = keyof typeof VOICE_ENGINES;

export interface Lane {
  engine: EngineId;
  text: string;
}

export interface Sample {
  id: "agree" | "majority" | "differ";
  lanes: Lane[];
  /** The scripted translation of the sentence. */
  english: string;
}

const heard = (engine: EngineId, text: string): Lane => ({ engine, text });

export const SAMPLES: Sample[] = [
  {
    id: "agree",
    english: "The weather is nice today, let's take a walk in the park after work.",
    lanes: [
      heard("sensevoice", "今天天气很好，我们下班后去公园散步吧。"),
      heard("funasr", "今天天气很好，我们下班后去公园散步吧。"),
      heard("qwen", "今天天气很好，我们下班后去公园散步吧。"),
    ],
  },
  {
    id: "majority",
    english: "Please finish last week's report; it is needed for tomorrow's meeting.",
    lanes: [
      heard("sensevoice", "把上周的周报补上，明天开会要用。"),
      heard("funasr", "把上周的周包补上，明天开会要用。"),
      heard("qwen", "把上周的周报补上，明天开会要用。"),
    ],
  },
  {
    id: "differ",
    english: "Keep the latency of this interface under one hundred milliseconds.",
    lanes: [heard("sensevoice", "这个接口的延迟要控制在一百毫秒以内。"), heard("funasr", "这个借口的延迟要控制在一百毫秒以内。")],
  },
];

export interface Option {
  text: string;
  engines: EngineId[];
}

export interface Resolution {
  kind: "agree" | "majority" | "differ";
  /** The most supported text first. */
  options: Option[];
}

export function resolve(lanes: Lane[]): Resolution {
  const options: Option[] = [];
  for (const lane of lanes) {
    const same = options.find((option) => option.text === lane.text);
    if (same) same.engines.push(lane.engine);
    else options.push({ text: lane.text, engines: [lane.engine] });
  }
  options.sort((a, b) => b.engines.length - a.engines.length);
  const kind = options.length === 1 ? "agree" : options[0]!.engines.length * 2 > lanes.length ? "majority" : "differ";
  return { kind, options };
}

/** Splits `text` into runs, marking the characters the other text does not share (longest common subsequence). */
export function differences(text: string, other: string): { text: string; differs: boolean }[] {
  const a = [...text];
  const b = [...other];
  const length = Array.from({ length: a.length + 1 }, () => new Array<number>(b.length + 1).fill(0));
  for (let i = a.length - 1; i >= 0; i--) {
    for (let j = b.length - 1; j >= 0; j--) length[i]![j] = a[i] === b[j] ? length[i + 1]![j + 1]! + 1 : Math.max(length[i + 1]![j]!, length[i]![j + 1]!);
  }
  const runs: { text: string; differs: boolean }[] = [];
  for (let i = 0, j = 0; i < a.length; ) {
    const shared = a[i] === b[j];
    if (!shared && j < b.length && length[i]![j + 1]! > length[i + 1]![j]!) {
      j++;
      continue;
    }
    const last = runs[runs.length - 1];
    if (last && last.differs === !shared) last.text += a[i];
    else runs.push({ text: a[i]!, differs: !shared });
    i++;
    if (shared) j++;
  }
  return runs;
}
