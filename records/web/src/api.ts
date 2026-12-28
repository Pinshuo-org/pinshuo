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
  /** Texts undone by Backspace right after they went in; not counted in `decisions` (decision 0064 step 9). */
  undone: number;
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

// ---- Quality, speech comparison and hourly rhythm (decision 0053). They match records/src/quality.rs and records/src/speech_report.rs. ----

export interface Tally {
  decisions: number;
  first_choice: number;
  undone: number;
}

/** The two ways a selection reaches the records (decision 0054). */
export interface ByInput {
  /** Chosen in the Gateway's candidate list. */
  candidate_list: Tally;
  /** Reported by the frontend after a segmented (panel) composition. Cannot be undone, and has no source or lexicon information. */
  segments: Tally;
}

/** Median and 90th percentile in milliseconds; all zero when nothing was measured. */
export interface Spread {
  count: number;
  p50_ms: number;
  p90_ms: number;
}

/** What came right after an undone candidate-list selection (records/src/quality.rs `FollowUp`). */
export interface FollowUp {
  /** Next pinyin selection used as many letters and took the first candidate. */
  same_letters_first: number;
  /** Next pinyin selection used as many letters and took a lower candidate: the wanted word was not first. */
  same_letters_lower: number;
  /** Next pinyin selection used a different number of letters. */
  other_letters: number;
  /** Next selection was speech. */
  speech: number;
  /** Nothing within `window_ms`. */
  none: number;
}

export interface UndoFollowUp {
  window_ms: number;
  /** The undone word was the first candidate. */
  undone_first: FollowUp;
  /** The undone word was a lower candidate. */
  undone_lower: FollowUp;
}

export interface PinyinQuality extends Tally {
  from: string;
  to: string;
  days: number;
  ranks: { r0: number; r1_2: number; r3_4: number; r5_9: number; r10_plus: number };
  mrr: number;
  lexicon: Tally;
  non_lexicon: Tally;
  by_source: Record<string, Tally & { sole: number }>;
  /** Keyed by the number of fused backends; "0" means the event did not say. */
  by_backends: Record<string, Tally>;
  by_length: Array<Tally & { label: string }>;
  by_input: ByInput;
  /** Absent from servers older than this field. */
  undo_follow_up?: UndoFollowUp;
}

export interface EngineReport {
  lanes: number;
  empty: number;
  human_cards: number;
  human_won: number;
  majority_cases: number;
  majority_agree: number;
  /** Heard by other engines but not by this one. */
  no_speech: number;
  /** Answered with an error. */
  failed: number;
  /** Had not answered when the wait ended (decision 0054). */
  timeout: number;
  blank: number;
  /** Still recognising when the user cancelled. */
  pending: number;
  /** How long this engine took to answer, from the key release. */
  answered: Spread;
  /** `answered` split by how long the key was held, in seconds, shortest first. Absent from servers older than this field. */
  answered_by_hold?: Array<Spread & { label: string }>;
  /** Utterances whose chosen text came from this engine and stayed. */
  chosen: number;
  /** Utterances whose chosen text came from this engine and were undone by Backspace right after. */
  undone: number;
}

export interface SpeechReport {
  from: string;
  to: string;
  days: number;
  decisions: number;
  /** Utterances undone by Backspace right after they went in; in no other number of this report. */
  undone: number;
  comparable: number;
  unanimous: number;
  contested: number;
  human: number;
  with_majority: number;
  overrode_majority: number;
  /** Utterances nobody heard anything in. */
  no_speech: number;
  all_failed: number;
  /** Cancelled after the key was released, before the result. */
  cancelled: number;
  /** Some engines gave text and some did not. */
  partial: number;
  /** How long the key was held. */
  hold: Spread;
  /** How long people waited after releasing the key until they went on. */
  wait: Spread;
  engines: Record<string, EngineReport>;
}

export interface Hour {
  hour: number;
  pinyin_decisions: number;
  speech_decisions: number;
  output_chars: number;
}

export interface Hourly {
  from: string;
  to: string;
  days: number;
  hours: Hour[];
}

function windowQuery(days: number): string {
  return `days=${days}&tz_offset_minutes=${localOffsetMinutes()}`;
}

export const loadQuality = (days: number, signal: AbortSignal) =>
  getJson<PinyinQuality>(`/api/stats/quality?${windowQuery(days)}`, signal);
export const loadSpeechReport = (days: number, signal: AbortSignal) =>
  getJson<SpeechReport>(`/api/stats/speech?${windowQuery(days)}`, signal);
export const loadHourly = (days: number, signal: AbortSignal) =>
  getJson<Hourly>(`/api/stats/hourly?${windowQuery(days)}`, signal);

// ---- Utterances (decision 0058). Matches records/src/utterances.rs. The API that carries text and sound. ----

export interface UtteranceLane {
  engine: string;
  text: string;
  answered_ms: number;
}

export interface Utterance {
  /** `yyyymmddThhmmssZ-xxxxxxxx`: also the audio file's name. */
  id: string;
  time_ms: number;
  /** `speech`: a decision was made; `miss`: no text came out, or only some engines gave any. */
  kind: "speech" | "miss";
  selection: string | null;
  text: string;
  chosen_engines: string[];
  lanes: UtteranceLane[];
  hold_ms: number;
  wait_ms: number;
  undone: boolean;
  rechosen: boolean;
  miss_kind: string | null;
  miss_engines: Array<{ engine: string; reason: string }>;
  /** Null when the file is gone (pruned, cleared) or was never written. */
  audio: { bytes: number; duration_ms: number | null } | null;
}

export type UtterancePage =
  | { enabled: false }
  | { enabled: true; total: number; with_audio: number; audio_bytes: number; items: Utterance[] };

export function loadUtterances(params: { limit: number; offset: number; signal: AbortSignal }): Promise<UtterancePage> {
  return getJson<UtterancePage>(`/api/utterances?limit=${params.limit}&offset=${params.offset}`, params.signal);
}

export const utteranceAudioUrl = (id: string): string => `/api/utterances/${id}/audio`;
