import type { Translate } from "./i18n";
import type { EngineReport, PinyinQuality, SpeechReport, Tally } from "./api";

/** An engine needs at least this many human decisions before it can be recommended: a handful of cards says nothing. */
export const MIN_HUMAN_CARDS = 20;
/** A group needs at least this many samples before a hint is drawn from it. */
export const MIN_SAMPLES = 10;

/** `undone / (decisions + undone)`; `null` when there is nothing to divide. */
export function undoRate(t: Tally): number | null {
  const all = t.decisions + t.undone;
  return all > 0 ? t.undone / all : null;
}

export function ratio(part: number, whole: number): number | null {
  return whole > 0 ? part / whole : null;
}

export type Recommendation =
  | { kind: "engine"; engine: string; rate: number; cards: number; runnerUp?: { engine: string; rate: number } }
  | { kind: "not-enough-data"; cards: number };

/** The engine whose text people picked most often, among engines with enough human decisions. Ties are broken by the larger sample, then by name. */
export function recommendEngine(engines: Record<string, EngineReport>): Recommendation {
  const rated = Object.entries(engines)
    .filter(([, e]) => e.human_cards >= MIN_HUMAN_CARDS)
    .map(([engine, e]) => ({ engine, rate: e.human_won / e.human_cards, cards: e.human_cards }))
    .sort((a, b) => b.rate - a.rate || b.cards - a.cards || a.engine.localeCompare(b.engine));
  const total = Object.values(engines).reduce((n, e) => Math.max(n, e.human_cards), 0);
  const best = rated[0];
  if (!best) return { kind: "not-enough-data", cards: total };
  const next = rated[1];
  return { kind: "engine", ...best, runnerUp: next && { engine: next.engine, rate: next.rate } };
}

/** Plain-language observations drawn from the pinyin quality numbers. Each only appears when its group has enough samples. */
export function qualityHints(q: PinyinQuality, t: Translate): string[] {
  const hints: string[] = [];
  const lex = undoRate(q.lexicon);
  const other = undoRate(q.non_lexicon);
  if (lex !== null && other !== null && q.lexicon.decisions + q.lexicon.undone >= MIN_SAMPLES && lex >= 2 * other && lex - other >= 0.05) {
    hints.push(t("hint.lexicon"));
  }
  const deep = q.ranks.r3_4 + q.ranks.r5_9 + q.ranks.r10_plus;
  if (q.decisions >= MIN_SAMPLES * 5 && deep / q.decisions >= 0.15) {
    hints.push(t("hint.deepRank"));
  }
  const weakest = q.by_length
    .filter((l) => l.decisions + l.undone >= MIN_SAMPLES * 3)
    .map((l) => ({ label: l.label, rate: l.first_choice / Math.max(1, l.decisions) }))
    .sort((a, b) => a.rate - b.rate)[0];
  if (weakest && q.decisions > 0 && weakest.rate + 0.2 <= q.first_choice / q.decisions) {
    hints.push(t("hint.length", { label: weakest.label, rate: Math.round(weakest.rate * 100) }));
  }
  return hints;
}

/** Undo rate of the selections made in the candidate list: the only ones that can be undone. */
export function candidateUndoRate(q: PinyinQuality): number | null {
  return undoRate(q.by_input.candidate_list);
}

/** Share of the speech decisions that needed no choice card because every engine agreed. */
export function cardsAvoided(r: SpeechReport): number | null {
  return ratio(r.unanimous, r.comparable);
}

/** How many times an engine was asked and answered or failed to: lanes with text plus the ones without. Cancelled ones are not counted, there was no outcome. */
export function engineAttempts(e: EngineReport): number {
  return e.lanes + e.no_speech + e.failed + e.timeout + e.blank;
}

/** Share of attempts in which the engine failed outright. */
export function failureRate(e: EngineReport): number | null {
  return ratio(e.failed, engineAttempts(e));
}

/** Share of attempts in which the engine had not answered when the wait ended. */
export function timeoutRate(e: EngineReport): number | null {
  return ratio(e.timeout, engineAttempts(e));
}

/** Share of attempts in which the engine returned nothing usable: it heard nothing while others did, or answered with blank text. */
export function silentRate(e: EngineReport): number | null {
  return ratio(e.no_speech + e.blank + e.empty, engineAttempts(e));
}

/** Share of voice texts undone by Backspace right after they went in: `undone / (decisions + undone)`; `null` without any. */
export function speechUndoRate(r: Pick<SpeechReport, "decisions" | "undone">): number | null {
  return ratio(r.undone, r.decisions + r.undone);
}

/** The same for the texts one engine gave: `undone / (chosen + undone)`. */
export function engineUndoRate(e: Pick<EngineReport, "chosen" | "undone">): number | null {
  return ratio(e.undone, e.chosen + e.undone);
}

/** Utterances that produced no text at all: nobody heard anything, every engine failed, or the user gave up waiting. */
export function lostUtterances(r: SpeechReport): number {
  return r.no_speech + r.all_failed + r.cancelled;
}

/**
 * How long the records can stay silent before the overview says so. A person who types every day but not through the night
 * would trip anything shorter; a day without a single decision is worth a look. Change it here and nowhere else.
 */
export const STALE_AFTER_MS = 24 * 60 * 60 * 1000;

/** Whether the newest event is older than `STALE_AFTER_MS`. Having no events at all is not "stale": the overview has its own message for that. */
export function isStale(lastMs: number | null, now: number): boolean {
  return lastMs !== null && now - lastMs > STALE_AFTER_MS;
}
