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
export function qualityHints(q: PinyinQuality): string[] {
  const hints: string[] = [];
  const lex = undoRate(q.lexicon);
  const other = undoRate(q.non_lexicon);
  if (lex !== null && other !== null && q.lexicon.decisions + q.lexicon.undone >= MIN_SAMPLES && lex >= 2 * other && lex - other >= 0.05) {
    hints.push("Words added from your personal lexicon are undone much more often than other words; the lexicon may have learned some wrong words. Check it with `pinshuo lexicon`.");
  }
  const deep = q.ranks.r3_4 + q.ranks.r5_9 + q.ranks.r10_plus;
  if (q.decisions >= MIN_SAMPLES * 5 && deep / q.decisions >= 0.15) {
    hints.push("More than 15% of the words you pick are not among the first three candidates. Words you pick that often could be added to the personal lexicon so they rank higher.");
  }
  const weakest = q.by_length
    .filter((l) => l.decisions + l.undone >= MIN_SAMPLES * 3)
    .map((l) => ({ label: l.label, rate: l.first_choice / Math.max(1, l.decisions) }))
    .sort((a, b) => a.rate - b.rate)[0];
  if (weakest && q.decisions > 0 && weakest.rate + 0.2 <= q.first_choice / q.decisions) {
    hints.push(`Words that use ${weakest.label} letters are chosen first far less often than the rest (${Math.round(weakest.rate * 100)}%): candidate order is weakest there.`);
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

/** Utterances that produced no text at all: nobody heard anything, every engine failed, or the user gave up waiting. */
export function lostUtterances(r: SpeechReport): number {
  return r.no_speech + r.all_failed + r.cancelled;
}
