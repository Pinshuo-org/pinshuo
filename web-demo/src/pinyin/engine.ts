/**
 * A small pinyin decoder for the demo: syllable segmentation, words from public/pinyin.txt, and the best sentence over
 * them. It stands in for the Wanxiang backend (librime with a grammar model), which does far better.
 */
export interface Word {
  text: string;
  /** round(10 * ln frequency). */
  weight: number;
}

export interface Dict {
  words: Map<string, Word[]>;
  syllables: Set<string>;
  /** Every leading part of a key of two syllables or more, so the walk stops early. */
  prefixes: Set<string>;
}

export interface Candidate {
  text: string;
  /** How many characters of the input this candidate consumes. */
  used: number;
}

export interface Decoded {
  /** The input split into syllables, such as `ni'hao`. */
  preedit: string;
  list: Candidate[];
}

interface Span {
  end: number;
  text: string;
  score: number;
  syllables: string[];
}

/** 10 * ln of the total frequency, taken off once per word: fewer, more frequent words win. */
const WORD_COST = 207;
/** An unfinished last syllable is a worse reading than a finished one. */
const PARTIAL_COST = 40;
/** A letter no word covers is the worst reading of all. */
const SKIP_COST = 10_000;
const MAX_SYLLABLES = 4;
const MAX_CANDIDATES = 60;

export function parseDict(source: string): Dict {
  const words = new Map<string, Word[]>();
  const syllables = new Set<string>();
  const prefixes = new Set<string>();
  for (const line of source.split("\n")) {
    const tab = line.indexOf("\t");
    if (tab < 0) continue;
    const key = line.slice(0, tab);
    words.set(
      key,
      line
        .slice(tab + 1)
        .split(" ")
        .map((item) => {
          const at = item.search(/\d/);
          return { text: item.slice(0, at), weight: Number(item.slice(at)) };
        }),
    );
    const parts = key.split(" ");
    for (const part of parts) syllables.add(part);
    for (let i = 1; i < parts.length; i++) prefixes.add(parts.slice(0, i).join(" "));
  }
  return { words, syllables, prefixes };
}

/** The syllables that can be read at `at`: whole ones, and at the very end also those the rest is the start of. */
function syllablesAt(dict: Dict, input: string, at: number): { syllable: string; end: number; partial: boolean }[] {
  const found: { syllable: string; end: number; partial: boolean }[] = [];
  for (let end = at + 1; end <= Math.min(input.length, at + 6); end++) {
    const piece = input.slice(at, end);
    if (piece.includes("'")) break;
    if (dict.syllables.has(piece)) found.push({ syllable: piece, end, partial: false });
    else if (end === input.length) {
      for (const syllable of dict.syllables) if (syllable.startsWith(piece)) found.push({ syllable, end, partial: true });
    }
  }
  return found;
}

function spansAt(dict: Dict, input: string, start: number): Span[] {
  const spans: Span[] = [];
  const walk = (at: number, key: string, syllables: string[], partial: boolean) => {
    let from = at;
    while (input[from] === "'") from++;
    for (const next of syllablesAt(dict, input, from)) {
      const nextKey = key ? `${key} ${next.syllable}` : next.syllable;
      const nextSyllables = [...syllables, input.slice(from, next.end)];
      const unfinished = partial || next.partial;
      const found = dict.words.get(nextKey);
      // A few words per span are enough for the sentence; the candidate list takes more of the ones at the start.
      for (const word of found?.slice(0, start === 0 ? 30 : 3) ?? []) {
        spans.push({ end: next.end, text: word.text, score: word.weight - WORD_COST - (unfinished ? PARTIAL_COST : 0), syllables: nextSyllables });
      }
      if (nextSyllables.length < MAX_SYLLABLES && dict.prefixes.has(nextKey)) walk(next.end, nextKey, nextSyllables, unfinished);
    }
  };
  walk(start, "", [], false);
  return spans;
}

export function decode(dict: Dict, input: string): Decoded {
  const length = input.length;
  const spans = Array.from({ length }, (_, at) => spansAt(dict, input, at));
  const best: { score: number; span?: Span }[] = Array.from({ length: length + 1 }, () => ({ score: 0 }));
  for (let at = length - 1; at >= 0; at--) {
    let choice: { score: number; span?: Span } = { score: best[at + 1]!.score - SKIP_COST };
    for (const span of spans[at]!) {
      const score = span.score + best[span.end]!.score;
      if (score > choice.score) choice = { score, span };
    }
    best[at] = choice;
  }

  const sentence: Span[] = [];
  const preedit: string[] = [];
  for (let at = 0; at < length; ) {
    const span = best[at]!.span;
    if (span) {
      sentence.push(span);
      preedit.push(...span.syllables);
      at = span.end;
    } else {
      if (input[at] !== "'") preedit.push(input[at]!);
      at++;
    }
  }

  const list: Candidate[] = [];
  const seen = new Set<string>();
  const add = (text: string, used: number) => {
    if (seen.has(text) || list.length >= MAX_CANDIDATES) return;
    seen.add(text);
    list.push({ text, used });
  };
  if (sentence.length > 1) add(sentence.map((span) => span.text).join(""), sentence[sentence.length - 1]!.end);
  for (const span of [...(spans[0] ?? [])].sort((a, b) => b.end - a.end || b.score - a.score)) add(span.text, span.end);
  return { preedit: preedit.join("'"), list };
}
