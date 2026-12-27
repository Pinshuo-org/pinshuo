/** What a key does while typing: pure functions over the composition, so the tests need no page. */
import { decode, type Candidate, type Decoded, type Dict } from "../pinyin/engine";

export const PAGE_SIZE = 5;

export interface Composition {
  /** Letters not yet turned into text. */
  letters: string;
  /** Parts already chosen from the start of the input, waiting for the rest. */
  picked: { text: string; letters: string }[];
  /** Index of the highlighted candidate in the whole list. */
  highlight: number;
}

export const EMPTY: Composition = { letters: "", picked: [], highlight: 0 };

export interface Outcome {
  next: Composition;
  /** Text to put into the editor. */
  commit?: string;
  /** False when the key is the application's to handle. */
  handled: boolean;
}

const FULL_WIDTH: Record<string, string> = { ",": "，", ".": "。", "?": "？", "!": "！", ":": "：", ";": "；", "(": "（", ")": "）", "\\": "、" };

export const composing = (state: Composition): boolean => state.letters !== "";

export const pickedText = (state: Composition): string => state.picked.map((part) => part.text).join("");

export function choose(dict: Dict, state: Composition, index: number): Outcome {
  const candidate: Candidate | undefined = decode(dict, state.letters).list[index];
  if (!candidate) return { next: state, handled: true };
  const rest = state.letters.slice(candidate.used).replace(/^'+/, "");
  if (!rest) return { next: EMPTY, commit: pickedText(state) + candidate.text, handled: true };
  return { next: { letters: rest, picked: [...state.picked, { text: candidate.text, letters: state.letters.slice(0, candidate.used) }], highlight: 0 }, handled: true };
}

export function press(dict: Dict, state: Composition, key: string, options: { chinese: boolean; fullPunctuation: boolean }, decoded?: Decoded): Outcome {
  const pass: Outcome = { next: state, handled: false };
  const keep = (next: Composition): Outcome => ({ next, handled: true });
  if (!options.chinese) return pass;
  if (/^[a-z]$/.test(key)) return keep({ ...state, letters: state.letters + key, highlight: 0 });

  if (!composing(state)) {
    const punctuation = options.fullPunctuation ? FULL_WIDTH[key] : undefined;
    return punctuation ? { next: state, commit: punctuation, handled: true } : pass;
  }

  const list = (decoded ?? decode(dict, state.letters)).list;
  const move = (to: number) => keep({ ...state, highlight: Math.max(0, Math.min(list.length - 1, to)) });
  const page = Math.floor(state.highlight / PAGE_SIZE);

  if (key === "'") return keep({ ...state, letters: state.letters + key });
  if (key === " ") return choose(dict, state, state.highlight);
  if (/^[1-9]$/.test(key)) return Number(key) <= PAGE_SIZE ? choose(dict, state, page * PAGE_SIZE + Number(key) - 1) : keep(state);
  if (key === "Enter") return { next: EMPTY, commit: pickedText(state) + state.letters, handled: true };
  if (key === "Escape") return keep(EMPTY);
  if (key === "ArrowDown") return move(state.highlight + 1);
  if (key === "ArrowUp") return move(state.highlight - 1);
  if (key === "PageDown" || key === "=") return (page + 1) * PAGE_SIZE < list.length ? move((page + 1) * PAGE_SIZE) : keep(state);
  if (key === "PageUp" || key === "-") return page > 0 ? move((page - 1) * PAGE_SIZE) : keep(state);
  if (key === "Backspace") {
    const letters = state.letters.slice(0, -1);
    const last = state.picked[state.picked.length - 1];
    // Deleting the last letter after a partial choice takes that choice back.
    if (!letters && last) return keep({ letters: last.letters, picked: state.picked.slice(0, -1), highlight: 0 });
    return keep({ ...state, letters, highlight: 0 });
  }
  const punctuation = options.fullPunctuation ? FULL_WIDTH[key] : FULL_WIDTH[key] && key;
  if (punctuation) {
    const chosen = list[state.highlight];
    return { next: EMPTY, commit: pickedText(state) + (chosen ? chosen.text + state.letters.slice(chosen.used) : state.letters) + punctuation, handled: true };
  }
  // Other keys do not reach the application while a composition is open, apart from the named ones like Shift.
  return key.length === 1 ? keep(state) : pass;
}
