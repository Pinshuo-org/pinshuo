# /// script
# requires-python = "==3.12.*"
# dependencies = ["funasr", "torch", "torchaudio", "transformers", "huggingface_hub", "numpy", "pypinyin"]
# ///
"""Second fork experiment: does remembering earlier choices help, by word and by pronunciation?

Run after `fork_experiment.py`, whose `forks.jsonl` supplies the audio scores. Both memories only see utterances older than the one
being decided. The word memory counts what was confirmed before among the same readings. The pronunciation memory cuts each fork out
of the recording (CTC forced alignment of the base sentence) and compares its encoder vector with the cuts confirmed earlier for
each reading. Vectors are kept in memory only. Prints and writes counts and ratios, never text.

    uv run fork_memory.py --audio-dir DIR --events-dir DIR [...]
"""

import argparse
import collections
import json
import os
from pathlib import Path

from fork_experiment import TRAIN_SHARE, Acoustic, fit, join, scorable, utterances

TOP = 3  # the most similar earlier cuts that vote for a reading
PRIOR = 1.0  # weight of "no preference" in the per-set rate


class WordMemory:
    """What was confirmed before, per set of competing readings and per reading."""

    def __init__(self):
        self.sets = collections.defaultdict(collections.Counter)
        self.offered, self.chosen = collections.Counter(), collections.Counter()

    def features(self, readings):
        """Per reading: [rate within this exact set, rate anywhere], both zero when never seen."""
        seen = self.sets.get(frozenset(readings), {})
        total, n = sum(seen.values()), len(readings)
        return [[(seen.get(r, 0) + PRIOR / n) / (total + PRIOR) - 1 / n,
                 (self.chosen[r] + 0.5) / (self.offered[r] + 1) - 0.5] for r in readings]

    def add(self, readings, truth):
        self.sets[frozenset(readings)][truth] += 1
        self.offered.update(readings)
        self.chosen[truth] += 1


def relative(similarities):
    """Similarity of each reading minus the mean of those that have a memory; all zero with fewer than two."""
    known = [s for s in similarities if s is not None]
    if len(known) < 2:
        return [0.0] * len(similarities)
    mean = sum(known) / len(known)
    return [0.0 if s is None else s - mean for s in similarities]


def cuts(acoustic, path, base, spans):
    """One unit vector per span (token positions of `base`), or None where it cannot be aligned."""
    import torch
    import torchaudio.functional as AF

    model, seen = acoustic.model, {}
    original = model.ctc.log_softmax

    def keep(x):
        seen["frames"], seen["logp"] = x, original(x)
        return seen["logp"]

    model.ctc.log_softmax = keep
    try:
        acoustic.score(path, [join(base)])
    finally:
        model.ctc.log_softmax = original
    frames, logp = seen["frames"][0, 4:], seen["logp"][:, 4:]
    frames = frames - frames.mean(0)  # takes out most of what the whole recording shares: room, microphone
    encode = lambda words: acoustic.tokenizer.encode(join(words).lower()) if words else []
    targets = encode(base)
    if not targets or len(targets) * 2 > len(frames):
        return [None] * len(spans)
    path_, scores = AF.forced_align(logp, torch.tensor([targets]), blank=model.blank_id)
    where = AF.merge_tokens(path_[0], scores[0], blank=model.blank_id)
    if len(where) != len(targets):
        return [None] * len(spans)
    out = []
    for a, b in spans:
        i, j = len(encode(base[:a])), min(len(encode(base[:b])), len(targets))
        if j > i:
            start, end = where[i].start, where[j - 1].end
        else:  # something inserted: the gap between the neighbours
            start = where[i - 1].end if i else 0
            end = where[i].start if i < len(where) else len(frames)
        vector = frames[max(0, start - 1):min(len(frames), end + 1)].mean(0)
        out.append((vector / vector.norm()).numpy())
    return out


def evaluate(rows):
    import numpy as np

    ids = sorted({r["id"] for r in rows})
    train_ids = set(ids[:int(len(ids) * TRAIN_SHARE)])
    n = len(rows[0]["support"][0])
    words, pron, audio = [n, n + 1], [n + 2], [n + 3]
    for r in rows:
        ac = np.array(r["ac"])
        r["x"] = np.column_stack([np.array(r["support"]), np.array(r["words"]), r["pron"], ac - ac.max()])
    train = [(r["x"], r["truth"]) for r in rows if r["id"] in train_ids]
    base = list(range(n))
    models = {name: (cols, fit(train, cols)) for name, cols in (
        ("engine_history", base), ("+words", base + words), ("+pron", base + pron),
        ("+words+pron", base + words + pron), ("+words+pron+audio", base + words + pron + audio))}
    test = [r for r in rows if r["id"] not in train_ids]
    for r in test:
        r["right"] = {name: int(np.argmax(r["x"][:, c] @ w)) == r["truth"] for name, (c, w) in models.items()}
    rng = np.random.default_rng(0)

    def summary(group):
        if not group:
            return {"forks": 0}
        out = {"forks": len(group), "accuracy": {m: round(sum(r["right"][m] for r in group) / len(group), 3) for m in models}}
        # 95% interval of the gain over engine history, resampling whole utterances
        by = collections.defaultdict(lambda: np.zeros(len(models) + 1))
        for r in group:
            by[r["id"]] += [r["right"][m] for m in models] + [1]
        t = np.array(list(by.values()))
        s = t[rng.integers(0, len(t), (2000, len(t)))].sum(axis=1)
        out["gain_95"] = {m: [round(float(q), 3) for q in np.quantile((s[:, k] - s[:, 0]) / s[:, -1], [0.025, 0.975])]
                          for k, m in enumerate(models) if k}
        return out

    kinds = sorted({r["kind"] for r in test})
    report = {g: summary([r for r in test if g == "all" or r["kind"] == g]) for g in ["all"] + kinds}
    covered = [r for r in test if r["remembered"] >= 2]  # two or more readings have earlier cuts
    report["pron_covered"] = {}
    for g in ("all", "mixed_zh_en"):
        group = [r for r in covered if g == "all" or r["kind"] == g]
        part = summary(group)
        if group:
            part["pron_alone"] = round(sum(int(np.argmax(r["pron"])) == r["truth"] for r in group) / len(group), 3)
            part["most_chosen_alone"] = round(sum(int(np.argmax([w[0] for w in r["words"]])) == r["truth"] for r in group) / len(group), 3)
        report["pron_covered"][g] = part
    report["word_seen_share"] = round(sum(any(w[0] for w in r["words"]) for r in test) / len(test), 3)
    return report


def main(argv=None):
    state = Path(os.environ.get("XDG_STATE_HOME") or Path.home() / ".local/state") / "pinshuo/fork-experiment"
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--events-dir", action="append", required=True)
    parser.add_argument("--audio-dir", action="append", required=True)
    parser.add_argument("--out", type=Path, default=state)
    args = parser.parse_args(argv)

    import numpy as np
    from pypinyin import lazy_pinyin

    cached = collections.defaultdict(list)
    for line in (args.out / "forks.jsonl").read_text(encoding="utf-8").splitlines():
        row = json.loads(line)
        cached[row["id"]].append(row)
    found, _ = utterances(args.events_dir, args.audio_dir)
    acoustic, words, heard = Acoustic(), WordMemory(), collections.defaultdict(list)
    rows, stats = [], collections.Counter()
    for u in found:
        base, spots = scorable(u["lanes"], u["final"], lambda t: "".join(lazy_pinyin(t)), stats)
        old = cached.get(u["id"])
        if not old:
            continue
        # the cached rows must be these forks, in this order
        if [(r["kind"], r["truth"], len(r["ac"])) for r in old] != [(g, rs.index(s["truth"]), len(rs)) for s, rs, g in spots]:
            stats["utterances_changed_since_scoring"] += 1
            continue
        vectors = cuts(acoustic, u["audio"], base, [s["span"] for s, _, _ in spots])
        for row, (spot, readings, _), vector in zip(old, spots, vectors):
            sims = [None if vector is None or not heard[r] else float(np.sort(np.stack(heard[r]) @ vector)[-TOP:].mean()) for r in readings]
            row.update(words=words.features(readings), pron=relative(sims), remembered=sum(s is not None for s in sims))
            rows.append(row)
        for (spot, readings, _), vector in zip(spots, vectors):  # learnt only after the whole utterance was decided
            words.add(readings, spot["truth"])
            if vector is None:
                stats["forks_not_aligned"] += 1
            else:
                heard[spot["truth"]].append(vector)
    report = {"forks_used": len(rows), "not_aligned": stats["forks_not_aligned"],
              "changed": stats["utterances_changed_since_scoring"], **evaluate(rows)}
    os.umask(0o077)
    (args.out / "memory.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
