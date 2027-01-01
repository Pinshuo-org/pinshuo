# /// script
# requires-python = "==3.12.*"
# dependencies = ["funasr", "torch", "torchaudio", "transformers", "huggingface_hub", "numpy", "pypinyin"]
# ///
"""Offline experiment: should a learnt `wrong -> right` replacement be gated by the sound?

A rule is what a person's confirmation changed in an engine's text. When an engine later writes the wrong side again, a text rule
replaces it every time. The audio gate replaces it only if that stretch of the recording is closer to the cuts where the person
corrected it than to the cuts where they kept it. Every decision uses older utterances only.

Read-only. Runs on this machine; recognised text is kept in memory only, and the output is counts.

    uv run fork_gate.py --audio-dir DIR --events-dir DIR [--audio-dir ...] [--limit N]
"""

import argparse
import collections
import difflib
import json
import os
from pathlib import Path

from fork_experiment import ASCII_WORD, TRAIN_SHARE, boundaries, utterances

MAX_SPAN = 4  # tokens on either side of a rule; longer changes are rewrites, not a misheard word
TOP = 3  # the most similar earlier cuts that speak for a side
THRESHOLDS = [t / 20 for t in range(-2, 19)]  # tried on the older decisions


def rules(lane, final):
    """[(start, wrong, right)] token tuples: what turned `lane` into `final`, replacements only."""
    out = []
    for tag, i1, i2, j1, j2 in difflib.SequenceMatcher(None, lane, final, autojunk=False).get_opcodes():
        if tag != "replace" or i2 - i1 > MAX_SPAN or j2 - j1 > MAX_SPAN:
            continue
        # One Chinese character alone would fire everywhere: take the unchanged neighbour with it.
        if i2 - i1 == 1 and not ASCII_WORD.match(lane[i1]):
            if i1 > 0 and j1 > 0 and lane[i1 - 1] == final[j1 - 1]:
                i1, j1 = i1 - 1, j1 - 1
            elif i2 < len(lane) and j2 < len(final) and lane[i2] == final[j2]:
                i2, j2 = i2 + 1, j2 + 1
            else:
                continue
        out.append((i1, tuple(lane[i1:i2]), tuple(final[j1:j2])))
    return out


def find(words, part):
    return [i for i in range(len(words) - len(part) + 1) if tuple(words[i:i + len(part)]) == part]


def similarity(vector, memory):
    """Mean of the TOP closest earlier cuts, or None with no memory."""
    if vector is None or not memory:
        return None
    best = sorted(sum(a * b for a, b in zip(vector, other)) for other in memory)[-TOP:]
    return sum(best) / len(best)


def replay(found, cut):
    """Walks the utterances oldest first. `cut(utterance, words, spans)` gives one unit vector (or None) per span.
    Returns the decisions: {"label": fix|keep|other, "fixed": n, "kept": n, "fix": similarity, "keep": similarity}."""
    memory = collections.defaultdict(lambda: {"fixed": [], "kept": [], "right": collections.Counter()})
    out = []
    for u in found:
        final, decided, learnt = u["final"], set(), set()
        pending = []  # (wrong, vector, list name, right): added only after the whole utterance was decided
        for words in dict.fromkeys(tuple(w) for _, w in u["lanes"]):  # each distinct text once
            lo, hi, _ = boundaries(words, final)
            wanted = []  # (start, wrong, actual, learn as)
            for start, wrong, right in rules(words, final):
                wanted.append((start, wrong, right, "fixed"))
            for wrong in list(memory):
                for start in find(words, wrong):
                    end = start + len(wrong)
                    if start not in lo or end not in hi:
                        continue
                    actual = tuple(final[lo[start]:hi[end]])
                    wanted.append((start, wrong, actual, "decide"))
                    if actual == wrong:
                        wanted.append((start, wrong, actual, "kept"))
            if not wanted:
                continue
            vectors = cut(u, list(words), [(s, s + len(w)) for s, w, _, _ in wanted])
            for (start, wrong, actual, what), vector in zip(wanted, vectors):
                key = (wrong, lo.get(start), actual)  # several engines writing the same thing count once
                if what != "decide":
                    if (what, key) not in learnt:
                        learnt.add((what, key))
                        pending.append((wrong, vector, what, actual))
                    continue
                known = memory[wrong]
                if not known["right"] or key in decided:
                    continue
                decided.add(key)
                right = known["right"].most_common(1)[0][0]
                out.append({"id": u["id"], "label": "fix" if actual == right else "keep" if actual == wrong else "other",
                            "fixed": known["right"][right], "kept": len(known["kept"]),
                            "fix": similarity(vector, known["fixed"]), "keep": similarity(vector, known["kept"])})
        for wrong, vector, what, actual in pending:
            # a "kept" entry counts only for a rule that exists
            if what == "kept" and wrong not in memory:
                continue
            if vector is not None:
                memory[wrong][what].append(vector)
            elif what == "kept":
                memory[wrong][what].append([])  # counted by the text rule, similar to nothing
            if what == "fixed":
                memory[wrong]["right"][actual] += 1
    return out


def sounds_wrong(d, threshold):
    """The audio side: closer to the corrected cuts than to the kept ones; with no kept cut, close enough to the corrected ones."""
    if d["fix"] is None:
        return False
    return d["fix"] > d["keep"] + threshold / 10 if d["keep"] is not None else d["fix"] >= threshold


def count(decisions, replaces):
    """Correct fixes, right text made wrong, wrong text left or swapped for another wrong one."""
    c = collections.Counter(decisions=len(decisions))
    for d in decisions:
        if replaces(d):
            c[{"fix": "fixed", "keep": "broke_right_text", "other": "changed_to_another_wrong"}[d["label"]]] += 1
        elif d["label"] == "fix":
            c["missed"] += 1
    c["net"] = c["fixed"] - c["broke_right_text"]
    return {k: c[k] for k in ("decisions", "fixed", "broke_right_text", "changed_to_another_wrong", "missed", "net")}


def evaluate(decisions):
    """The threshold is chosen on the older utterances; every number reported is from the newer ones."""
    ids = sorted({d["id"] for d in decisions})
    train_ids = set(ids[:int(len(ids) * TRAIN_SHARE)])
    train = [d for d in decisions if d["id"] in train_ids]
    test = [d for d in decisions if d["id"] not in train_ids]
    always = lambda d: True
    history = lambda d: d["fixed"] > d["kept"]
    out = {"train_decisions": len(train), "test_labels": dict(collections.Counter(d["label"] for d in test))}
    methods = {"text_always": always, "text_history": history}
    for name, base in (("audio_gate", always), ("history+audio_gate", history)):
        best = max(THRESHOLDS, key=lambda t: count(train, lambda d: base(d) and sounds_wrong(d, t))["net"])
        out[name + "_threshold"] = best
        methods[name] = lambda d, base=base, t=best: base(d) and sounds_wrong(d, t)
    out["test"] = {name: count(test, replaces) for name, replaces in methods.items()}
    return out


def main(argv=None):
    state = Path(os.environ.get("XDG_STATE_HOME") or Path.home() / ".local/state") / "pinshuo/fork-experiment"
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--events-dir", action="append", required=True)
    parser.add_argument("--audio-dir", action="append", required=True)
    parser.add_argument("--limit", type=int, help="only the newest N utterances (to try the pipeline)")
    parser.add_argument("--out", type=Path, default=state)
    args = parser.parse_args(argv)

    from fork_experiment import Acoustic
    from fork_memory import cuts

    found, counts = utterances(args.events_dir, args.audio_dir)
    if args.limit:
        found = found[-args.limit:]
    acoustic, stats = Acoustic(), collections.Counter()

    def cut(u, words, spans):
        try:
            vectors = cuts(acoustic, u["audio"], words, spans)
        except Exception as error:  # one unreadable recording must not end the run; the type only, never the text
            stats["cut_failed_" + type(error).__name__] += 1
            return [None] * len(spans)
        return [None if v is None else v.tolist() for v in vectors]

    report = {"utterances": counts, "cut_failures": dict(stats), **evaluate(replay(found, cut))}
    os.umask(0o077)
    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / "gate.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
