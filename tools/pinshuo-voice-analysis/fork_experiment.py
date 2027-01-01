# /// script
# requires-python = "==3.12.*"
# dependencies = ["funasr", "torch", "torchaudio", "transformers", "huggingface_hub", "numpy", "pypinyin"]
# ///
"""Offline experiment: does the retained audio help to pick the reading the user confirmed at a fork?

A fork is a place where the speech engines wrote different things. For every fork of every utterance a person confirmed on the
choice card, each reading is put back into one base sentence and scored by a text model and by a CTC acoustic model.

Read-only. Runs on this machine; the models are downloaded once from Hugging Face and nothing is uploaded. It prints and writes
counts and ratios only, never recognised text.

    uv run fork_experiment.py --audio-dir DIR --events-dir DIR [--audio-dir ...] [--limit N]
"""

import argparse
import collections
import difflib
import json
import os
import re
import shutil
import subprocess
from pathlib import Path

import voice_analysis

TOKEN = re.compile(r"[A-Za-z]+|[0-9]+|[^\W_A-Za-z0-9]")  # punctuation and spaces are not tokens
ASCII_WORD = re.compile(r"[A-Za-z0-9]")
NUMERALS = set("0123456789零一二两三四五六七八九十百千万亿点")
NEAR_SOUND = 0.6  # similarity of two toneless pinyin strings above which readings "sound alike"
TRAIN_SHARE = 0.6  # the oldest share of the utterances trains the weights, the rest is scored


def tokens(text):
    return TOKEN.findall(text or "")


def join(words):
    out = ""
    for word in words:
        if out and ASCII_WORD.match(out[-1]) and ASCII_WORD.match(word[0]):
            out += " "
        out += word
    return out


def boundaries(base, other):
    """For each boundary of `base` that can be mapped, the earliest and latest matching boundary of `other`."""
    lo, hi = {}, {}

    def note(i, j):
        lo[i] = min(lo.get(i, j), j)
        hi[i] = max(hi.get(i, j), j)

    changed = []
    for tag, i1, i2, j1, j2 in difflib.SequenceMatcher(None, base, other, autojunk=False).get_opcodes():
        if tag == "equal":
            for k in range(i2 - i1 + 1):
                note(i1 + k, j1 + k)
        else:
            note(i1, j1)
            note(i2, j2)
            changed.append((i1, i2))
    return lo, hi, changed


def forks(lanes, final):
    """`lanes` are [(engine, tokens)] in configuration order. Returns (base, [fork]); a fork is
    {"span": (a, b), "readings": {reading: [engine, ...]}, "truth": reading or None}."""
    texts = [tuple(words) for _, words in lanes]
    votes = collections.Counter(texts)
    base = max(texts, key=lambda t: votes[t])  # most written; a tie goes to the earlier lane
    maps = [boundaries(base, words) for words in texts]
    spans = []
    for a, b in sorted(span for _, _, changed in maps for span in changed):
        if spans and a <= spans[-1][1]:
            spans[-1][1] = max(spans[-1][1], b)
        else:
            spans.append([a, b])
    final = tuple(final)
    flo, fhi, _ = boundaries(base, final)
    found = []
    for a, b in spans:
        readings = collections.defaultdict(list)
        for (engine, _), words, (lo, hi, _) in zip(lanes, texts, maps):
            readings[words[lo[a]:hi[b]]].append(engine)
        truth = final[flo[a]:fhi[b]] if a in flo and b in fhi else None
        found.append({"span": (a, b), "readings": dict(readings), "truth": truth})
    return base, found


def kind(readings, sound):
    """What separates the readings. `sound(text)` gives the toneless pinyin of a text."""
    readings = list(readings)
    plain = ["".join(r).lower() for r in readings]
    if len(set(plain)) == 1:
        return "writing"
    if any(set(p) & set("0123456789") for p in plain) and all(p and set(p) <= NUMERALS for p in plain):
        return "writing"
    if not all(plain):
        return "insert_delete"
    sounds = [sound(p) for p in plain]
    if len(set(sounds)) == 1:
        return "homophone"
    if any(re.search("[a-z]", p) for p in plain):
        return "mixed_zh_en"
    if all(difflib.SequenceMatcher(None, sounds[0], s).ratio() >= NEAR_SOUND for s in sounds[1:]):
        return "near_sound"
    return "other"


def scorable(lanes, final, sound, stats):
    """The forks worth scoring: (base, [(fork, readings, kind)]); a fork needs two readings and the confirmed one among them."""
    base, spots = forks(lanes, final)
    out = []
    for spot in spots:
        readings = list(spot["readings"])
        if len(readings) < 2:
            continue
        group = kind(readings, sound)
        stats["forks_" + group] += 1
        if spot["truth"] not in spot["readings"]:
            stats["truth_not_a_reading_" + group] += 1
            continue
        out.append((spot, readings, group))
    return base, out


def utterances(events_dirs, audio_dirs):
    """Human-confirmed speech events with differing lanes and audio on disk, oldest first, each once."""
    seen, out, counts = set(), [], collections.Counter()
    for events_dir in events_dirs:
        for event in voice_analysis.load_events(events_dir):
            uid = event["utterance_id"]
            if uid in seen or event["type"] != "speech":
                continue
            seen.add(uid)
            counts["speech_with_utterance_id"] += 1
            if event.get("selection") != "human_confirm":
                continue
            counts["human_confirm"] += 1
            final = event.get("text", "")
            undone = False
            for c in event["corrections"]:
                if c.get("kind") == "rechosen" and c.get("text"):
                    final = c["text"]
                undone = undone or c.get("kind") == "undone_by_backspace"
            if undone:
                counts["dropped_undone"] += 1
                continue
            paths = (voice_analysis.audio_path(d, uid) for d in audio_dirs)
            path = next((p for p in paths if p.is_file()), None)
            if path is None:
                counts["dropped_no_audio"] += 1
                continue
            lanes = [(lane.get("engine_id"), tokens(lane.get("text"))) for lane in event.get("lanes", [])]
            lanes = [(engine, words) for engine, words in lanes if words]
            if len({tuple(words) for _, words in lanes}) < 2:
                counts["dropped_lanes_agree"] += 1
                continue
            out.append({"id": uid, "audio": path, "lanes": lanes, "final": tokens(final)})
    counts["used"] = len(out)
    return sorted(out, key=lambda u: u["id"]), counts


class Acoustic:
    """SenseVoiceSmall's CTC head: the log-likelihood of a sentence given the whole recording."""

    def __init__(self, model="FunAudioLLM/SenseVoiceSmall"):
        from funasr import AutoModel

        auto = AutoModel(model=model, hub="hf", device="cpu", disable_update=True)
        self.model, self.frontend, self.tokenizer = auto.model.eval(), auto.kwargs["frontend"], auto.kwargs["tokenizer"]
        self.ffmpeg = shutil.which("ffmpeg")

    def read(self, path):
        """The samples of a retained recording: 16 kHz mono float32."""
        return subprocess.run([self.ffmpeg, "-nostdin", "-v", "error", "-i", str(path), "-f", "f32le", "-ac", "1", "-ar", "16000", "-"],
                              check=True, capture_output=True).stdout

    def encode(self, pcm):
        """The encoder's frames for float32 samples, shape (1, 4 + frames, size); the first four answer the query tokens."""
        import torch
        from funasr.utils.load_utils import extract_fbank

        m = self.model
        with torch.no_grad():
            speech, lengths = extract_fbank(torch.frombuffer(bytearray(pcm), dtype=torch.float32), data_type="sound", frontend=self.frontend)
            norm = m.embed(torch.LongTensor([[m.textnorm_dict["woitn"]]]))
            language = m.embed(torch.LongTensor([[m.lid_dict["auto"]]]))
            event = m.embed(torch.LongTensor([[1, 2]]))
            speech = torch.cat((language, event, norm, speech), dim=1)
            encoded = m.encoder(speech, lengths + 4)
            return encoded[0] if isinstance(encoded, tuple) else encoded

    def score(self, path, sentences):
        import torch

        m = self.model
        with torch.no_grad():
            logp = m.ctc.log_softmax(self.encode(self.read(path)))[0, 4:]
            targets = [self.tokenizer.encode(s.lower()) for s in sentences]
            loss = torch.nn.functional.ctc_loss(
                logp.unsqueeze(1).expand(-1, len(targets), -1), torch.tensor([i for t in targets for i in t]),
                torch.full((len(targets),), len(logp)), torch.tensor([len(t) for t in targets]),
                blank=m.blank_id, reduction="none", zero_infinity=False)
        return [max(-x, -1e4) for x in loss.tolist()]  # a sentence longer than the audio scores -inf


class TextModel:
    """A small local language model: the log-probability of a sentence."""

    def __init__(self, name):
        import torch
        from transformers import AutoModelForCausalLM, AutoTokenizer

        self.device = "mps" if torch.backends.mps.is_available() else "cpu"
        self.tokenizer = AutoTokenizer.from_pretrained(name)
        self.model = AutoModelForCausalLM.from_pretrained(name, dtype=torch.float32).to(self.device).eval()

    def score(self, sentences):
        import torch

        out = []
        for sentence in sentences:
            ids = torch.tensor([[self.tokenizer.eos_token_id] + self.tokenizer.encode(sentence)], device=self.device)
            with torch.no_grad():
                logp = self.model(ids).logits[0, :-1].log_softmax(-1)
            out.append(logp.gather(1, ids[0, 1:, None]).sum().item())
        return out


def fit(groups, columns, steps=600, rate=0.5, l2=1e-3):
    """Conditional logistic regression: `groups` are (features, index of the right row)."""
    import numpy as np

    x = np.concatenate([g[:, columns] for g, _ in groups])
    scale = x.std(axis=0) + 1e-9
    x = x / scale
    starts = np.cumsum([0] + [len(g) for g, _ in groups[:-1]])
    sizes = np.array([len(g) for g, _ in groups])
    right = starts + np.array([t for _, t in groups])
    w = np.zeros(x.shape[1])
    for _ in range(steps):
        z = x @ w
        p = np.exp(z - np.repeat(np.maximum.reduceat(z, starts), sizes))
        p /= np.repeat(np.add.reduceat(p, starts), sizes)
        w -= rate * ((p @ x - x[right].sum(axis=0)) / len(groups) + l2 * w)
    return w / scale


def evaluate(rows, engines):
    """Accuracy per fork kind of each method, on the newer utterances; weights come from the older ones."""
    import numpy as np

    ids = sorted({r["id"] for r in rows})
    train_ids = set(ids[:int(len(ids) * TRAIN_SHARE)])
    for r in rows:
        lm, ac = np.array(r["lm"]), np.array(r["ac"])
        r["x"] = np.column_stack([np.array(r["support"]), lm - lm.max(), ac - ac.max()])
    n = len(engines) + 1  # engine indicators and the vote share
    lm, ac = n, n + 1
    train = [(r["x"], r["truth"]) for r in rows if r["id"] in train_ids]
    models = {name: (cols, fit(train, cols)) for name, cols in (
        ("engine_history", list(range(n))), ("history+text", list(range(n)) + [lm]),
        ("history+audio", list(range(n)) + [ac]), ("history+text+audio", list(range(n)) + [lm, ac]))}
    hits, totals = collections.defaultdict(collections.Counter), collections.Counter()
    for r in rows:
        if r["id"] in train_ids:
            continue
        picks = {"majority": r["majority"], "text_only": int(np.argmax(r["lm"])), "audio_only": int(np.argmax(r["ac"]))}
        picks.update({name: int(np.argmax(r["x"][:, cols] @ w)) for name, (cols, w) in models.items()})
        for group in (r["kind"], "all"):
            totals[group] += 1
            for name, pick in picks.items():
                hits[group][name] += pick == r["truth"]
    return {"train_utterances": len(train_ids), "train_forks": len(train), "test_forks": dict(totals),
            "accuracy": {g: {m: round(h / totals[g], 3) for m, h in hits[g].items()} for g in totals}}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--events-dir", action="append", required=True)
    parser.add_argument("--audio-dir", action="append", required=True)
    parser.add_argument("--text-model", default="Qwen/Qwen3-0.6B")
    parser.add_argument("--limit", type=int, help="only the newest N utterances (to try the pipeline)")
    parser.add_argument("--out", type=Path, default=Path(os.environ.get("XDG_STATE_HOME") or Path.home() / ".local/state") / "pinshuo/fork-experiment")
    args = parser.parse_args(argv)

    from pypinyin import lazy_pinyin

    def sound(text):
        return "".join(lazy_pinyin(text))

    found, counts = utterances(args.events_dir, args.audio_dir)
    if args.limit:
        found = found[-args.limit:]
    print(json.dumps(counts), flush=True)
    engines = sorted({engine for u in found for engine, _ in u["lanes"]})
    acoustic, text = Acoustic(), TextModel(args.text_model)
    rows, stats = [], collections.Counter()
    for number, u in enumerate(found, 1):
        base, spots = scorable(u["lanes"], u["final"], sound, stats)
        sentences, pending = [], []
        for spot, readings, group in spots:
            a, b = spot["span"]
            pending.append((spot, readings, group, len(sentences)))
            sentences += [join(base[:a] + reading + base[b:]) for reading in readings]
        if not pending:
            continue
        try:
            ac, lm = acoustic.score(u["audio"], sentences), text.score(sentences)
        except subprocess.CalledProcessError:
            stats["audio_unreadable"] += 1
            continue
        for spot, readings, group, start in pending:
            support = [[float(e in spot["readings"][r]) for e in engines] for r in readings]
            for row, r in zip(support, readings):
                row.append(len(spot["readings"][r]) / len(u["lanes"]))
            # most engines; a tie goes to the reading of the earlier lane
            order = [engine for engine, _ in u["lanes"]]
            majority = max(range(len(readings)), key=lambda i: (len(spot["readings"][readings[i]]), -min(map(order.index, spot["readings"][readings[i]]))))
            rows.append({"id": u["id"], "kind": group, "support": support, "majority": majority, "truth": readings.index(spot["truth"]),
                         "ac": ac[start:start + len(readings)], "lm": lm[start:start + len(readings)]})
        if number % 100 == 0:
            print("scored %d/%d" % (number, len(found)), flush=True)

    report = {"utterances": counts, "engines": engines, "text_model": args.text_model, "forks": dict(sorted(stats.items())), **evaluate(rows, engines)}
    os.umask(0o077)
    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / "summary.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    (args.out / "forks.jsonl").write_text("".join(json.dumps({k: v for k, v in r.items() if k != "x"}) + "\n" for r in rows), encoding="utf-8")  # scores only, no text
    print(json.dumps(report, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
