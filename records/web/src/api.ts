// Matches the responses of records/src/api.rs one to one. For the definitions see the top of records/src/stats.rs.

export interface PinyinCounts {
  decisions: number;
  letters: number;
  chars: number;
  first_choice: number;
  from_lexicon: number;
  undone: number;
}

export interface SpeechCounts {
  decisions: number;
  chars: number;
  human_confirm: number;
  auto_agreed: number;
  auto_countdown: number;
  pick_lane: number;
  single_engine: number;
  rechosen: number;
  deliberation_ms_total: number;
}

export interface Counts {
  input_letters: number;
  speech_segments: number;
  output_chars: number;
  pinyin: PinyinCounts;
  speech: SpeechCounts;
}

export interface Day extends Counts {
  date: string;
}

export interface Summary {
  from: string;
  to: string;
  days: number;
  active_days: number;
  totals: Counts;
  pinyin_sources: Record<string, number>;
  speech_engines: Record<string, number>;
}

export interface Status {
  files: number;
  decisions: number;
  rows: number;
  skipped_lines: number;
  boot_changes: number;
  gaps: number;
  missed_events: number;
  first_ms: number | null;
  last_ms: number | null;
}

export interface Snapshot {
  days: Day[];
  summary: Summary;
  status: Status;
}

export type VocabLang = "zh" | "en";
export type LangFilter = "all" | VocabLang;

export interface VocabEntry {
  word: string;
  count: number;
  pinyin: number;
  speech: number;
  lang: VocabLang;
}

export interface VocabPage {
  total_words: number;
  total_occurrences: number;
  matched_words: number;
  matched_occurrences: number;
  offset: number;
  limit: number;
  items: VocabEntry[];
}

/** The local time's offset from UTC in minutes (480 for UTC+8). */
export function localOffsetMinutes(now: Date = new Date()): number {
  return -now.getTimezoneOffset();
}

async function getJson<T>(path: string, signal: AbortSignal): Promise<T> {
  const response = await fetch(path, { signal });
  if (!response.ok) throw new Error(`${path}: HTTP ${response.status}`);
  return (await response.json()) as T;
}

export async function loadSnapshot(days: number, signal: AbortSignal): Promise<Snapshot> {
  const query = `days=${days}&tz_offset_minutes=${localOffsetMinutes()}`;
  const [daily, summary, status] = await Promise.all([
    getJson<{ days: Day[] }>(`/api/stats/daily?${query}`, signal),
    getJson<Summary>(`/api/stats/summary?${query}`, signal),
    getJson<Status>("/api/status", signal),
  ]);
  return { days: daily.days, summary, status };
}

export async function loadVocabulary(params: {
  q: string;
  lang: LangFilter;
  limit: number;
  offset: number;
  signal: AbortSignal;
}): Promise<VocabPage> {
  const search = new URLSearchParams({
    q: params.q,
    lang: params.lang,
    limit: String(params.limit),
    offset: String(params.offset),
  });
  return getJson<VocabPage>(`/api/stats/vocabulary?${search.toString()}`, params.signal);
}
