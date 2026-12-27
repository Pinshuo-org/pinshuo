#!/usr/bin/env python3
"""Builds public/pinyin.txt, the web demo's small pinyin dictionary, from the Wanxiang release Pinshuo pins.

Source: rime_wanxiang (https://github.com/amzxyz/rime_wanxiang), CC BY 4.0. The output is a subset with the tone
marks removed and the weights rounded; see web-demo/README.md for the attribution.

    python3 -I web-demo/scripts/build-dict.py <rime-wanxiang-base.zip> web-demo/public/pinyin.txt
"""
import math
import sys
import unicodedata
import zipfile

WORDS = 35000  # words of 2 to 4 characters, the heaviest ones
MIN_CHAR_WEIGHT = 20  # single characters lighter than this are rare enough to leave out


def plain(syllable: str) -> str:
    """`nǐ` -> `ni`, `lǜ` -> `lv`: what is typed on a keyboard."""
    decomposed = unicodedata.normalize("NFD", syllable.split(";")[0]).replace("u\u0308", "v")
    return "".join(c for c in decomposed if "a" <= c <= "z")


def entries(archive: zipfile.ZipFile, name: str):
    body = False
    for line in archive.read(name).decode("utf-8").splitlines():
        if not body:
            body = line == "..."
            continue
        fields = line.split("\t")
        if len(fields) < 3 or line.startswith("#") or not fields[2].isdigit():
            continue
        syllables = [plain(s) for s in fields[1].split()]
        if len(syllables) == len(fields[0]) and all(syllables):
            yield " ".join(syllables), fields[0], int(fields[2])


def main(source: str, target: str) -> None:
    best: dict[tuple[str, str], int] = {}
    with zipfile.ZipFile(source) as archive:
        words = sorted((e for e in entries(archive, "dicts/jichu.dict.yaml") if 2 <= len(e[1]) <= 4), key=lambda e: (-e[2], e[0], e[1]))
        chars = [e for e in entries(archive, "dicts/zi.dict.yaml") if len(e[1]) == 1 and e[2] >= MIN_CHAR_WEIGHT]
    for key, text, weight in words[:WORDS] + chars:
        best[key, text] = max(weight, best.get((key, text), 0))
    groups: dict[str, list[tuple[int, str]]] = {}
    for (key, text), weight in best.items():
        groups.setdefault(key, []).append((weight, text))
    with open(target, "w", encoding="utf-8", newline="\n") as out:
        for key in sorted(groups):
            ranked = sorted(groups[key], key=lambda e: (-e[0], e[1]))
            # The weight is kept as round(10 * ln w): all the ranking needs, in two or three digits.
            out.write(key + "\t" + " ".join(f"{text}{round(10 * math.log(max(weight, 1)))}" for weight, text in ranked) + "\n")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
