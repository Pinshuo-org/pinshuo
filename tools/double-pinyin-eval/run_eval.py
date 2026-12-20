#!/usr/bin/env python3
"""Offline eval: double pinyin (Wanxiang-family flypy schema) against full pinyin on the same synthetic text.

Needs two running backends (see README.md): one with --schema double_pinyin_flypy, one with --schema rime_ice,
both built from the same data copy (tools/double-pinyin-eval/prepare_data.py). The keys for double pinyin come from
the flypy schema's own speller algebra (rime_schema.py), not from a table in this file.

Run (uv provides the Python dependencies for this run only):
    uv run --with grpcio --with grpcio-tools --with pypinyin python3 tools/double-pinyin-eval/run_eval.py \
        --double-socket /run/.../flypy.sock --full-socket /run/.../rime-ice.sock \
        --schema-dir <data copy> --out <results dir>

Output: a summary printed to stdout (counts and rates only, no text), summary.json, key_table.tsv and details.jsonl
in the results directory. details.jsonl holds the typed keys and candidate texts of the synthetic corpus, so keep it
out of the repository.
"""

from __future__ import annotations

import argparse
import json
import statistics
import sys
from collections import Counter, defaultdict
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import rime_schema  # noqa: E402  (local module)
import engine_client  # noqa: E402

REPO_ROOT = HERE.parent.parent

# One zero-initial syllable each, with a character it should produce (chosen by hand; the expected character is a
# plain common reading). Used for the zero-initial check.
ZERO_INITIAL = [
    ("a", "啊"), ("o", "哦"), ("e", "鹅"), ("ai", "爱"), ("an", "安"), ("ang", "昂"),
    ("ao", "奥"), ("ei", "欸"), ("en", "恩"), ("eng", "嗯"), ("er", "二"), ("ou", "欧"),
]
PREFIX_BUCKETS = ("1", "2", "3", "4", "5", "6+")


def bucket(k: int) -> str:
    return PREFIX_BUCKETS[min(k, 6) - 1]


def load_corpus(path: Path) -> list[tuple[str, str]]:
    rows = []
    for line in path.read_text(encoding="utf-8").splitlines()[1:]:
        if not line.strip():
            continue
        kind, text = line.split("\t", 1)
        rows.append((kind, text))
    return rows


def syllables_of(text: str) -> list[str]:
    from pypinyin import Style, lazy_pinyin

    syls = lazy_pinyin(text, style=Style.NORMAL)
    if len(syls) != len(text):
        raise SystemExit("pypinyin returned a different number of syllables than characters")
    return [s.lower() for s in syls]


class Scheme:
    """Typed-key generator for one scheme: 'double' (flypy, derived from the schema) or 'full' (identity)."""

    def __init__(self, name: str, schema: rime_schema.Schema | None) -> None:
        self.name = name
        self.schema = schema

    def code(self, syl: str) -> str:
        return self.schema.code(syl) if self.schema else syl

    def display(self, typed: str) -> str:
        return self.schema.display(typed) if self.schema else typed

    def keys(self, syls: list[str], apostrophe: bool = False) -> str:
        """Keys for the syllables, with no delimiter (the engine segments) or with an explicit apostrophe between them."""
        return ("'" if apostrophe else "").join(self.code(s) for s in syls)

    def expected_preedit(self, syls: list[str]) -> str:
        return "'".join(self.display(self.code(s)) for s in syls)


def type_keys(engine, session: str, keys: str):
    """Types keys one by one. Returns (last outcome, last snapshot, per-key latencies in ms)."""
    last, snap, lat = None, 0, []
    for ch in keys:
        vk = engine_client.VK_APOSTROPHE if ch == "'" else ord(ch.upper())
        out, snap = engine.key(session, vk)
        lat.append(out.elapsed_ms)
        last = out
    return last, snap, lat


def candidate_rank(texts: list[str], expected: str):
    return texts.index(expected) + 1 if expected in texts else None


def is_ascii_noise(text: str) -> bool:
    return bool(text) and all(ord(c) < 128 for c in text)


def dictionary_words(schema_dir: Path) -> set[str]:
    """First column of the lexicon files the flypy and rime-ice schemas import (public upstream data, read locally)."""
    words: set[str] = set()
    for name in ("8105", "base", "ext", "others", "tencent"):
        path = schema_dir / "cn_dicts" / f"{name}.dict.yaml"
        if not path.exists():
            continue
        with path.open(encoding="utf-8") as fh:
            for line in fh:
                if "\t" in line:
                    words.add(line.split("\t", 1)[0])
    return words


def record_text(engine, scheme: Scheme, syls: list[str], expected: str, kind: str, case: str, k: int | None, sent_len: int | None, lat_bucket: list[float], recs: list[dict], in_dict: bool | None = None) -> None:
    session = engine.new_session()
    keys = scheme.keys(syls)
    out, _, lat = type_keys(engine, session, keys)
    lat_bucket.extend(lat)
    texts = out.texts
    rank = candidate_rank(texts, expected)
    recs.append({
        "scheme": scheme.name, "kind": kind, "case": case, "k": k, "sent_len": sent_len, "n_syllables": len(syls),
        "expected": expected, "keys": keys, "code": out.code, "preedit": out.preedit,
        "top1": texts[0] if texts else "", "rank": rank, "top1_ok": rank == 1,
        "top5_ok": rank is not None and rank <= 5,
        "ascii_in_top5": sum(is_ascii_noise(t) for t in texts[:5]),
        "candidates_total": len(texts), "top5": texts[:5], "in_dict": in_dict,
    })
    engine.reset(session)


def run_scheme(engine, scheme: Scheme, rows: list[tuple[str, str]], lat: list[float], recs: list[dict], sel_recs: list[dict], half_recs: list[dict], apos_recs: list[dict], zero_recs: list[dict], lexicon: set[str]) -> None:
    sentence_no = 0
    for kind, text in rows:
        syls = syllables_of(text)
        if kind == "word":
            record_text(engine, scheme, syls, text, "word", f"w{text}", None, None, lat, recs, in_dict=text in lexicon)
            continue
        sentence_no += 1
        case = f"s{sentence_no:03d}"
        n = len(text)
        for k in range(1, n + 1):
            record_text(engine, scheme, syls[:k], text[:k], "sentence_prefix", case, k, n, lat, recs)
        # Half-typed: k complete syllables plus the first key of the next one (an odd number of keys).
        for j in range(1, n):
            session = engine.new_session()
            first_key = scheme.code(syls[j])[0]
            keys = scheme.keys(syls[:j]) + first_key
            out, _, l2 = type_keys(engine, session, keys)
            lat.extend(l2)
            top1 = out.texts[0] if out.texts else ""
            half_recs.append({
                "scheme": scheme.name, "case": case, "j": j, "keys": keys, "preedit": out.preedit,
                "top1": top1, "top1_starts_with_prefix": top1.startswith(text[:j]) if top1 else False,
                "n_candidates": len(out.texts), "code": out.code,
            })
            engine.reset(session)
        # Apostrophe: the same syllables with an explicit delimiter between them.
        if n >= 2:
            plain_s = engine.new_session()
            plain_out, _, l3 = type_keys(engine, plain_s, scheme.keys(syls))
            engine.reset(plain_s)
            apos_s = engine.new_session()
            apos_out, _, l4 = type_keys(engine, apos_s, scheme.keys(syls, apostrophe=True))
            engine.reset(apos_s)
            lat.extend(l3 + l4)
            apos_recs.append({
                "scheme": scheme.name, "case": case, "same_top5": plain_out.texts[:5] == apos_out.texts[:5],
                "same_top1": (plain_out.texts[:1] == apos_out.texts[:1]),
                "plain_preedit": plain_out.preedit, "apos_preedit": apos_out.preedit,
                "plain_top1_ok": candidate_rank(plain_out.texts, text) == 1,
                "apos_top1_ok": candidate_rank(apos_out.texts, text) == 1,
            })
        # Partial selection: select the single-character candidate for the first syllable, then check the remainder.
        if n >= 2:
            session = engine.new_session()
            out, snap, l5 = type_keys(engine, session, scheme.keys(syls))
            lat.extend(l5)
            if text[0] in out.texts:
                idx = out.texts.index(text[0])
                sel = engine.select(session, snap, idx)
                expected_rest = scheme.expected_preedit(syls[1:])
                sel_recs.append({
                    "scheme": scheme.name, "case": case, "n_syllables": n, "commit_ok": sel.commit_text == text[0],
                    "code": sel.code, "preedit_after": sel.preedit, "expected_rest_preedit": expected_rest,
                    "remainder_preedit_ok": sel.preedit == expected_rest,
                    "top1_after": sel.texts[0] if sel.texts else "",
                    "remainder_top1_ok": bool(sel.texts) and sel.texts[0] == text[1:],
                    "remainder_top5_ok": text[1:] in sel.texts[:5],
                })
            engine.reset(session)
    # Zero-initial syllables: the derived code (double) or the syllable itself (full), and a literal spelling.
    for syl, char in ZERO_INITIAL:
        for label, typed in (("code", scheme.code(syl)), ("literal", syl)):
            session = engine.new_session()
            out, _, l6 = type_keys(engine, session, typed)
            lat.extend(l6)
            rank = candidate_rank(out.texts, char)
            zero_recs.append({
                "scheme": scheme.name, "syllable": syl, "form": label, "typed": typed,
                "preedit": out.preedit, "rank": rank, "top1_ok": rank == 1, "top5_ok": rank is not None and rank <= 5,
            })
            engine.reset(session)


def pct(num: int, den: int) -> str:
    return f"{num}/{den} ({100.0 * num / den:.1f}%)" if den else "0/0"


def summarise(recs: list[dict], scheme: str) -> dict:
    rs = [r for r in recs if r["scheme"] == scheme]
    out: dict = {}
    for label, sub in (
        ("sentence_prefix_all", [r for r in rs if r["kind"] == "sentence_prefix"]),
        ("sentence_whole", [r for r in rs if r["kind"] == "sentence_prefix" and r["k"] == r["sent_len"]]),
        ("word", [r for r in rs if r["kind"] == "word"]),
    ):
        den = len(sub)
        out[label] = {"n": den, "top1": sum(r["top1_ok"] for r in sub), "top5": sum(r["top5_ok"] for r in sub),
                      "ascii_in_top5_mean": round(statistics.mean(r["ascii_in_top5"] for r in sub), 3) if sub else 0}
    by_k = {}
    for b in PREFIX_BUCKETS:
        sub = [r for r in rs if r["kind"] == "sentence_prefix" and bucket(r["k"]) == b]
        by_k[b] = {"n": len(sub), "top1": sum(r["top1_ok"] for r in sub), "top5": sum(r["top5_ok"] for r in sub)}
    out["sentence_prefix_by_length"] = by_k
    return out


def pair_compare(recs: list[dict]) -> dict:
    index = {(r["scheme"], r["kind"], r["case"], r["k"]): r for r in recs}
    result = {}
    for kind in ("sentence_prefix", "word"):
        cnt = Counter()
        for (scheme, k_kind, case, k), r in index.items():
            if scheme != "double" or k_kind != kind:
                continue
            f = index.get(("full", kind, case, k))
            if f is None:
                continue
            for metric in ("top1_ok", "top5_ok"):
                d, fu = r[metric], f[metric]
                if d and not fu:
                    cnt[f"{metric}:double_only"] += 1
                elif fu and not d:
                    cnt[f"{metric}:full_only"] += 1
                elif d and fu:
                    cnt[f"{metric}:both"] += 1
                else:
                    cnt[f"{metric}:neither"] += 1
        result[kind] = dict(cnt)
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--double-socket", required=True, help="unix socket of the double_pinyin_flypy backend")
    parser.add_argument("--full-socket", required=True, help="unix socket of the rime_ice (full pinyin) backend")
    parser.add_argument("--schema-dir", required=True, type=Path, help="data copy that holds double_pinyin_flypy.schema.yaml")
    parser.add_argument("--out", required=True, type=Path, help="results directory (not committed)")
    parser.add_argument("--corpus", type=Path, default=HERE / "corpus.tsv")
    parser.add_argument("--repo-root", type=Path, default=REPO_ROOT)
    args = parser.parse_args()

    args.out.mkdir(parents=True, exist_ok=True)
    flypy = rime_schema.Schema.load(args.schema_dir / "double_pinyin_flypy.schema.yaml")
    rows = load_corpus(args.corpus)
    lexicon = dictionary_words(args.schema_dir)
    schemes = {"double": Scheme("double", flypy), "full": Scheme("full", None)}
    sockets = {"double": args.double_socket, "full": args.full_socket}

    recs: list[dict] = []
    sel_recs: list[dict] = []
    half_recs: list[dict] = []
    apos_recs: list[dict] = []
    zero_recs: list[dict] = []
    latency: dict[str, list[float]] = defaultdict(list)
    caps: dict[str, dict] = {}

    for name, scheme in schemes.items():
        engine = engine_client.Engine(args.repo_root, sockets[name])
        cap = engine.capabilities()
        caps[name] = {"engine_id": cap.engine_id, "engine_version": cap.engine_version,
                      "software": {k: v for k, v in cap.annotations.items() if k.startswith("software.")},
                      "features": sorted(k for k in cap.annotations if k.startswith("feature."))}
        run_scheme(engine, scheme, rows, latency[name], recs, sel_recs, half_recs, apos_recs, zero_recs, lexicon)
        engine.close()

    # Key table: every syllable in the dictionary inventory, typed as its derived double-pinyin code.
    dict_paths = [args.schema_dir / "cn_dicts" / f"{n}.dict.yaml" for n in ("8105", "base", "ext", "others")]
    inventory = rime_schema.inventory_from_dictionary([p for p in dict_paths if p.exists()])
    engine = engine_client.Engine(args.repo_root, sockets["double"])
    table_rows = []
    for syl in inventory:
        code = flypy.code(syl)
        expected = flypy.display(code)
        session = engine.new_session()
        out, _, l7 = type_keys(engine, session, code)
        latency["double"].extend(l7)
        table_rows.append((syl, code, expected, out.preedit, out.preedit == expected, len(out.texts)))
        engine.reset(session)
    engine.close()
    (args.out / "key_table.tsv").write_text(
        "syllable\tderived_code\tderived_display\tengine_preedit\tmatch\tcandidates\n"
        + "".join(f"{a}\t{b}\t{c}\t{d}\t{'yes' if e else 'no'}\t{f}\n" for a, b, c, d, e, f in table_rows),
        encoding="utf-8")
    key_table = {"syllables": len(table_rows), "preedit_matches_derived_display": sum(r[4] for r in table_rows),
                 "with_more_than_one_spelling": sum(len(set(flypy.spellings(s))) > 1 for s in inventory)}

    with (args.out / "details.jsonl").open("w", encoding="utf-8") as fh:
        for r in recs + sel_recs + half_recs + apos_recs + zero_recs:
            fh.write(json.dumps(r, ensure_ascii=False) + "\n")

    summary = {
        "corpus_sentences": sum(1 for k, _ in rows if k == "sentence"),
        "corpus_words": sum(1 for k, _ in rows if k == "word"),
        "backends": caps,
        "double": summarise(recs, "double"),
        "full": summarise(recs, "full"),
        "pairs": pair_compare(recs),
        "words_in_lexicon": {s: {"n": sum(1 for r in recs if r["scheme"] == s and r["kind"] == "word" and r["in_dict"]),
                                 "top1": sum(1 for r in recs if r["scheme"] == s and r["kind"] == "word" and r["in_dict"] and r["top1_ok"]),
                                 "top5": sum(1 for r in recs if r["scheme"] == s and r["kind"] == "word" and r["in_dict"] and r["top5_ok"])}
                             for s in schemes},
        "partial_selection": {s: {"n": sum(1 for r in sel_recs if r["scheme"] == s),
                                  "commit_ok": sum(r["commit_ok"] for r in sel_recs if r["scheme"] == s),
                                  "remainder_preedit_ok": sum(r["remainder_preedit_ok"] for r in sel_recs if r["scheme"] == s),
                                  "remainder_top1_ok": sum(r["remainder_top1_ok"] for r in sel_recs if r["scheme"] == s),
                                  "remainder_top5_ok": sum(r["remainder_top5_ok"] for r in sel_recs if r["scheme"] == s)}
                              for s in schemes},
        "half_typed": {s: {"n": sum(1 for r in half_recs if r["scheme"] == s),
                           "top1_starts_with_prefix": sum(r["top1_starts_with_prefix"] for r in half_recs if r["scheme"] == s)}
                       for s in schemes},
        "apostrophe": {s: {"n": sum(1 for r in apos_recs if r["scheme"] == s),
                           "same_top5": sum(r["same_top5"] for r in apos_recs if r["scheme"] == s),
                           "same_top1": sum(r["same_top1"] for r in apos_recs if r["scheme"] == s),
                           "plain_top1_ok": sum(r["plain_top1_ok"] for r in apos_recs if r["scheme"] == s),
                           "apos_top1_ok": sum(r["apos_top1_ok"] for r in apos_recs if r["scheme"] == s)}
                       for s in schemes},
        "zero_initial": {s: [{k: r[k] for k in ("syllable", "form", "typed", "preedit", "rank")}
                             for r in zero_recs if r["scheme"] == s] for s in schemes},
        "ascii_noise_cases_in_top5": {s: sum(1 for r in recs if r["scheme"] == s and r["ascii_in_top5"] > 0) for s in schemes},
        "key_table": key_table,
        "latency_ms": {s: {"n": len(v), "p50": round(statistics.median(v), 2) if v else None,
                           "p95": round(sorted(v)[int(0.95 * (len(v) - 1))], 2) if v else None,
                           "max": round(max(v), 2) if v else None} for s, v in latency.items()},
    }
    (args.out / "summary.json").write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")

    # Printed summary: counts and rates only.
    print(json.dumps({k: summary[k] for k in ("corpus_sentences", "corpus_words", "key_table", "partial_selection", "half_typed", "apostrophe", "latency_ms")}, ensure_ascii=False, indent=2))
    for s in ("double", "full"):
        d = summary[s]
        print(f"{s}: sentence prefixes top1 {pct(d['sentence_prefix_all']['top1'], d['sentence_prefix_all']['n'])}, top5 {pct(d['sentence_prefix_all']['top5'], d['sentence_prefix_all']['n'])}; "
              f"whole sentences top1 {pct(d['sentence_whole']['top1'], d['sentence_whole']['n'])}, top5 {pct(d['sentence_whole']['top5'], d['sentence_whole']['n'])}; "
              f"words top1 {pct(d['word']['top1'], d['word']['n'])}, top5 {pct(d['word']['top5'], d['word']['n'])}")
    print("pairs:", json.dumps(summary["pairs"], ensure_ascii=False))
    print("zero-initial (double, code form):", [(z["syllable"], z["rank"]) for z in summary["zero_initial"]["double"] if z["form"] == "code"])
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
