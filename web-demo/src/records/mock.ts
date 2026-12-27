/**
 * The records center's API with made-up data, answered in the page. The response types are the records center's own, so
 * a change to the API fails the type check here.
 */
import type { Counts, Day, Hourly, PinyinQuality, SpeechReport, Status, Summary, Tally, UtterancePage, VocabEntry, VocabPage } from "../../../records/web/src/api";

const PINYIN = { wanxiang: 0.62, qingjian: 0.23, libime: 0.15 };
const SPEECH = { sensevoice: 0.48, funasr: 0.22, qwen: 0.3 };

/** A number in [0, 1) that depends on the seed only, so every visit shows the same data. */
const noise = (seed: number) => {
  const value = Math.sin(seed * 12.9898) * 43758.5453;
  return value - Math.floor(value);
};

const scale = (share: Record<string, number>, total: number) => Object.fromEntries(Object.entries(share).map(([key, part]) => [key, Math.round(part * total)]));

function counts(seed: number, rest: boolean): Counts {
  const pinyin = rest ? 0 : Math.round(180 + noise(seed) * 420);
  const speech = rest ? 0 : Math.round(8 + noise(seed + 1) * 46);
  const chars = Math.round(pinyin * 2.3);
  const spoken = speech * 27;
  return {
    input_letters: Math.round(pinyin * 6.4),
    speech_segments: speech,
    output_chars: chars + spoken,
    pinyin: { decisions: pinyin, letters: Math.round(pinyin * 6.4), chars, first_choice: Math.round(pinyin * (0.84 + noise(seed + 2) * 0.08)), from_lexicon: Math.round(pinyin * 0.19), undone: Math.round(pinyin * 0.021) },
    speech: {
      decisions: speech,
      chars: spoken,
      human_confirm: Math.round(speech * 0.21),
      auto_agreed: Math.round(speech * 0.52),
      auto_countdown: Math.round(speech * 0.19),
      pick_lane: Math.round(speech * 0.08),
      single_engine: 0,
      rechosen: Math.round(speech * 0.04),
      deliberation_ms_total: speech * 900,
      undone: Math.round(speech * 0.03),
    },
  };
}

function add<T extends object>(a: T, b: T): T {
  return Object.fromEntries(Object.entries(a).map(([key, value]) => [key, typeof value === "number" ? value + ((b as Record<string, number>)[key] ?? 0) : add(value as object, (b as Record<string, object>)[key]!)])) as T;
}

function days(count: number, offsetMinutes: number, now: number): Day[] {
  return Array.from({ length: count }, (_, i) => {
    const date = new Date(now + offsetMinutes * 60_000 - (count - 1 - i) * 86_400_000);
    const day = Math.floor(date.getTime() / 86_400_000);
    // Quiet weekends, and never a quiet today.
    const rest = i < count - 1 && [0, 6].includes(date.getUTCDay()) && noise(day) < 0.6;
    return { date: date.toISOString().slice(0, 10), ...counts(day, rest) };
  });
}

function summary(list: Day[]): Summary {
  const totals = list.map(({ date: _, ...rest }) => rest as Counts).reduce(add);
  return {
    from: list[0]!.date,
    to: list[list.length - 1]!.date,
    days: list.length,
    active_days: list.filter((day) => day.output_chars > 0).length,
    totals,
    pinyin_sources: scale(PINYIN, totals.pinyin.decisions),
    speech_engines: scale(SPEECH, totals.speech.decisions),
  };
}

const tally = (decisions: number, first: number, undone: number): Tally => ({ decisions, first_choice: Math.round(decisions * first), undone: Math.round(decisions * undone) });

function quality(total: Summary): PinyinQuality {
  const n = total.totals.pinyin.decisions;
  const followUp = (share: number) => ({ same_letters_first: Math.round(n * share * 0.2), same_letters_lower: Math.round(n * share * 0.45), other_letters: Math.round(n * share * 0.2), speech: Math.round(n * share * 0.05), none: Math.round(n * share * 0.1) });
  return {
    from: total.from,
    to: total.to,
    days: total.days,
    ...tally(n, 0.88, 0.021),
    ranks: { r0: Math.round(n * 0.88), r1_2: Math.round(n * 0.08), r3_4: Math.round(n * 0.025), r5_9: Math.round(n * 0.01), r10_plus: Math.round(n * 0.005) },
    mrr: 0.92,
    lexicon: tally(Math.round(n * 0.19), 0.95, 0.012),
    non_lexicon: tally(Math.round(n * 0.81), 0.86, 0.023),
    by_source: Object.fromEntries(Object.entries(PINYIN).map(([id, share]) => [id, { ...tally(Math.round(n * share), 0.86 + share / 20, 0.02), sole: Math.round(n * share * 0.12) }])),
    by_backends: { "3": tally(n, 0.88, 0.021) },
    by_length: [
      { label: "1", ...tally(Math.round(n * 0.18), 0.74, 0.03) },
      { label: "2", ...tally(Math.round(n * 0.52), 0.89, 0.02) },
      { label: "3", ...tally(Math.round(n * 0.18), 0.93, 0.015) },
      { label: "4+", ...tally(Math.round(n * 0.12), 0.95, 0.014) },
    ],
    by_input: { candidate_list: tally(n, 0.88, 0.021), segments: tally(0, 0, 0) },
    undo_follow_up: { window_ms: 30_000, undone_first: followUp(0.008), undone_lower: followUp(0.012) },
  };
}

function speechReport(total: Summary): SpeechReport {
  const n = total.totals.speech.decisions;
  const spread = (p50: number) => ({ count: n, p50_ms: p50, p90_ms: Math.round(p50 * 1.9) });
  const engine = (share: number, answered: number) => ({
    lanes: n,
    empty: Math.round(n * 0.01),
    human_cards: Math.round(n * 0.29),
    human_won: Math.round(n * 0.29 * share),
    majority_cases: Math.round(n * 0.9),
    majority_agree: Math.round(n * 0.9 * (0.72 + share / 3)),
    no_speech: Math.round(n * 0.008),
    failed: Math.round(n * 0.006),
    timeout: Math.round(n * 0.01),
    blank: 0,
    pending: 0,
    answered: spread(answered),
    chosen: Math.round(n * share),
    undone: Math.round(n * share * 0.03),
  });
  return {
    from: total.from,
    to: total.to,
    days: total.days,
    decisions: n,
    undone: total.totals.speech.undone,
    comparable: Math.round(n * 0.96),
    unanimous: Math.round(n * 0.52),
    contested: Math.round(n * 0.44),
    human: Math.round(n * 0.29),
    with_majority: Math.round(n * 0.9),
    overrode_majority: Math.round(n * 0.03),
    no_speech: Math.round(n * 0.01),
    all_failed: 0,
    cancelled: Math.round(n * 0.02),
    partial: Math.round(n * 0.02),
    hold: spread(3400),
    wait: spread(900),
    engines: { sensevoice: engine(SPEECH.sensevoice, 420), funasr: engine(SPEECH.funasr, 610), qwen: engine(SPEECH.qwen, 880) },
  };
}

function hourly(total: Summary): Hourly {
  // A working day: morning, a lunch dip, afternoon and a little in the evening.
  const shape = [0, 0, 0, 0, 0, 0, 1, 2, 5, 9, 11, 8, 3, 6, 10, 11, 9, 6, 3, 4, 6, 5, 2, 1];
  const sum = shape.reduce((a, b) => a + b);
  return {
    from: total.from,
    to: total.to,
    days: total.days,
    hours: shape.map((weight, hour) => ({
      hour,
      pinyin_decisions: Math.round((total.totals.pinyin.decisions * weight) / sum),
      speech_decisions: Math.round((total.totals.speech.decisions * weight) / sum),
      output_chars: Math.round((total.totals.output_chars * weight) / sum),
    })),
  };
}

const WORDS: [string, VocabEntry["lang"]][] = [
  ["今天", "zh"], ["输入法", "zh"], ["会议", "zh"], ["版本", "zh"], ["周报", "zh"], ["接口", "zh"], ["延迟", "zh"], ["语音", "zh"], ["拼音", "zh"], ["容器", "zh"], ["发布", "zh"], ["文档", "zh"], ["配置", "zh"], ["公园", "zh"], ["天气", "zh"], ["咖啡", "zh"],
  ["release", "en"], ["review", "en"], ["container", "en"], ["latency", "en"], ["merge", "en"], ["meeting", "en"], ["pinyin", "en"], ["gateway", "en"],
];

function vocabulary(query: URLSearchParams): VocabPage {
  const all: VocabEntry[] = WORDS.map(([word, lang], i) => {
    const count = Math.round(420 / (1 + i * 0.35));
    const speech = Math.round(count * (0.1 + noise(i + 3) * 0.6));
    return { word, lang, count, speech, pinyin: count - speech };
  }).sort((a, b) => b.count - a.count);
  const q = (query.get("q") ?? "").toLowerCase();
  const lang = query.get("lang") ?? "all";
  const offset = Number(query.get("offset") ?? 0);
  const limit = Number(query.get("limit") ?? 100);
  const matched = all.filter((entry) => (lang === "all" || entry.lang === lang) && entry.word.includes(q));
  const occurrences = (list: VocabEntry[]) => list.reduce((n, entry) => n + entry.count, 0);
  return { total_words: all.length, total_occurrences: occurrences(all), matched_words: matched.length, matched_occurrences: occurrences(matched), offset, limit, items: matched.slice(offset, offset + limit) };
}

/** Made-up sentences, the same ones the playground plays. No audio: the demo records none. */
function utterances(now: number, query: URLSearchParams): UtterancePage {
  const sentences = ["今天天气很好，我们下班后去公园散步吧。", "把上周的周报补上，明天开会要用。", "这个接口的延迟要控制在一百毫秒以内。"];
  const items = sentences.map((text, i) => ({
    id: `demo-${i}`,
    time_ms: now - (i + 1) * 1_800_000,
    kind: "speech" as const,
    selection: ["auto_agreed", "auto_countdown", "human_confirm"][i]!,
    text,
    chosen_engines: i === 2 ? ["sensevoice"] : ["sensevoice", "qwen"],
    lanes: Object.keys(SPEECH).map((engine, n) => ({ engine, text: i === 2 && n === 1 ? text.replace("接口", "借口") : text, answered_ms: 420 + n * 210 })),
    hold_ms: 3200 + i * 400,
    wait_ms: 800 + i * 300,
    undone: false,
    rechosen: false,
    miss_kind: null,
    miss_engines: [],
    audio: null,
  }));
  const offset = Number(query.get("offset") ?? 0);
  return { enabled: true, total: items.length, with_audio: 0, audio_bytes: 0, items: items.slice(offset, offset + Number(query.get("limit") ?? 50)) };
}

/** The body of a GET, or `undefined` for a path the records center does not have. */
export function respond(path: string, query: URLSearchParams, now = Date.now()): unknown {
  const list = () => days(Math.min(366, Number(query.get("days") ?? 30)), Number(query.get("tz_offset_minutes") ?? 0), now);
  switch (path) {
    case "/api/stats/daily":
      return { days: list() };
    case "/api/stats/summary":
      return summary(list());
    case "/api/status": {
      const total = summary(days(90, 0, now));
      const decisions = total.totals.pinyin.decisions + total.totals.speech.decisions;
      const status: Status = { files: total.active_days, decisions, rows: decisions, skipped_lines: 0, boot_changes: 0, gaps: 0, missed_events: 0, first_ms: now - 90 * 86_400_000, last_ms: now - 120_000 };
      return status;
    }
    case "/api/stats/quality":
      return quality(summary(list()));
    case "/api/stats/speech":
      return speechReport(summary(list()));
    case "/api/stats/hourly":
      return hourly(summary(list()));
    case "/api/stats/vocabulary":
      return vocabulary(query);
    case "/api/utterances":
      return utterances(now, query);
    default:
      return undefined;
  }
}

/** Answers `/api/…` in the page; every other request goes to the network. */
export function installMock(): void {
  const network = window.fetch.bind(window);
  window.fetch = async (input, init) => {
    const url = new URL(input instanceof Request ? input.url : input, window.location.href);
    if (!url.pathname.startsWith("/api/")) return network(input, init);
    const body = respond(url.pathname, url.searchParams);
    return new Response(JSON.stringify(body ?? null), { status: body === undefined ? 404 : 200, headers: { "Content-Type": "application/json" } });
  };
}
