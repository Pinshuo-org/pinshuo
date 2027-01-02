#!/usr/bin/env python3
"""Scores <dir>/ondevice/*.jsonl against corpus.jsonl and prints one Markdown table row per engine.

- CER: character error rate after dropping case, spaces and punctuation, against the written sentence.
- Terms: positive clips whose expected hotwords all appear (loose: same normalisation; exact: as written).
- English / Chinese terms: the loose figure for sentences whose hotwords are all ASCII / all non-ASCII.
- False terms: clips where a hotword appears that the sentence does not contain.

Usage: python3 score.py --dir <synth.py output directory>
"""
import argparse
import json
from pathlib import Path

HERE = Path(__file__).parent


def loose(text):
    return "".join(c for c in text.lower() if c.isalnum())


def distance(a, b):
    row = list(range(len(b) + 1))
    for i, ca in enumerate(a, 1):
        prev, row[0] = row[0], i
        for j, cb in enumerate(b, 1):
            prev, row[j] = row[j], min(row[j] + 1, row[j - 1] + 1, prev + (ca != cb))
    return row[-1]


def pct(a, b):
    return f"{100 * a / b:.1f}%" if b else "-"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dir", required=True, type=Path)
    d = ap.parse_args().dir
    corpus = {r["id"]: r for r in map(json.loads, open(d / "corpus.jsonl", encoding="utf-8"))}
    ids = {c["clip"]: c["id"] for c in map(json.loads, open(d / "clips.jsonl", encoding="utf-8"))}
    terms = [w for w in (HERE / "vocabulary/hotwords/corpus.txt").read_text(encoding="utf-8").splitlines()
             if w and not w.startswith("#")]
    print("| engine | clips | CER | terms loose | terms exact | English terms | Chinese terms | false terms | model MB | peak MB | RTF |")
    print("|" + " --- |" * 11)
    for path in sorted((d / "ondevice").glob("*.jsonl")):
        errors = chars = pos = hit = exact = en = en_hit = zh = zh_hit = false = n = 0
        for line in open(path, encoding="utf-8"):
            result = json.loads(line)
            row = corpus[ids[result["clip"]]]
            text, ref = loose(result["text"]), loose(row["text"])
            n += 1
            errors += distance(ref, text)
            chars += len(ref)
            false += any(loose(t) in text and loose(t) not in ref for t in terms)
            expect = row["expect"]
            if not expect:
                continue
            ok = all(loose(t) in text for t in expect)
            pos += 1
            hit += ok
            exact += all(t in result["text"] for t in expect)
            if all(t.isascii() for t in expect):
                en, en_hit = en + 1, en_hit + ok
            elif not any(t.isascii() for t in expect):
                zh, zh_hit = zh + 1, zh_hit + ok
        meta_path = path.with_suffix(".meta.json")
        meta = json.loads(meta_path.read_text()) if meta_path.exists() else {}
        print(f"| {path.stem} | {n} | {pct(errors, chars)} | {pct(hit, pos)} | {pct(exact, pos)} | {pct(en_hit, en)} "
              f"| {pct(zh_hit, zh)} | {false} | {meta.get('model_mb', '-')} | {meta.get('peak_mb', '-')} | {meta.get('rtf', '-')} |")


if __name__ == "__main__":
    main()
