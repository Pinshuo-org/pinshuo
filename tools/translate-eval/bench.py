"""Latency and rough-quality check of local CPU translation candidates.

Synthetic sentences only (corpus.tsv, written for this test). Greedy decoding, one sentence at a time (an utterance is one request).
usage: bench.py llama <gguf> <threads> <label> | opus <threads> <label>

Environment: PROMPT_STYLE=flow (use the generic flow instruction instead of the model card prompt), LLAMA_SERVER (path of llama-server, required for `llama`), OPUS_DIR (directory with opus-zh-en, opus-en-zh and the st-* tokenizer
directories, required for `opus`), OUT_DIR (where out-<label>.json goes; default: the current directory). Nothing here touches real user data.
"""
import json, statistics, subprocess, sys, time, urllib.request, os, signal
import sacrebleu

W = os.path.dirname(os.path.abspath(__file__))
LLAMA = os.environ.get("LLAMA_SERVER", "llama-server")
OPUS = os.environ.get("OPUS_DIR", ".")
OUT = os.environ.get("OUT_DIR", ".")
rows = [l.rstrip("\n").split("\t") for l in open(f"{W}/corpus.tsv", encoding="utf-8") if l.strip()]


def stats(label, per_dir):
    out = {}
    for d, items in per_dir.items():
        ms = sorted(t for t, _, _ in items)
        hyp = [h for _, h, _ in items]
        ref = [r for _, _, r in items]
        chrf = sacrebleu.corpus_chrf(hyp, [ref]).score
        bleu = sacrebleu.corpus_bleu(hyp, [ref], tokenize="zh" if d == "en-zh" else "13a").score
        out[d] = dict(n=len(ms), p50=statistics.median(ms), p95=ms[int(len(ms) * 0.95) - 1 if len(ms) > 1 else 0], max=ms[-1], mean=statistics.mean(ms), chrf=round(chrf, 1), bleu=round(bleu, 1))
    print(label, json.dumps(out, ensure_ascii=False))
    json.dump({d: [dict(ms=round(t, 1), hyp=h, ref=r) for t, h, r in v] for d, v in per_dir.items()}, open(f"{OUT}/out-{label}.json", "w"), ensure_ascii=False, indent=1)


def run_llama(gguf, threads, label):
    port = 18080
    p = subprocess.Popen([LLAMA, "-m", gguf, "-t", str(threads), "-c", "2048", "--port", str(port), "-np", "1", "--no-webui", "--log-disable"],
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
    try:
        for _ in range(120):
            try:
                urllib.request.urlopen(f"http://127.0.0.1:{port}/health", timeout=1).read(); break
            except Exception:
                time.sleep(1)
        def ask(prompt):
            body = json.dumps(dict(messages=[{"role": "user", "content": prompt}], temperature=0, top_k=1, max_tokens=256, cache_prompt=False)).encode()
            t = time.perf_counter()
            r = json.load(urllib.request.urlopen(urllib.request.Request(f"http://127.0.0.1:{port}/v1/chat/completions", body, {"Content-Type": "application/json"})))
            return (time.perf_counter() - t) * 1000, r["choices"][0]["message"]["content"].strip(), r["usage"]
        def prompt(d, s):
            if os.environ.get("PROMPT_STYLE") == "flow":
                # The instruction of `Flow::translate` in crates/pinshuo-chain/src/llm.rs, followed by the text (decision 0066 item 3).
                lang = "English" if d == "zh-en" else "Chinese"
                return f"Translate the text into {lang}. Keep the meaning, names and numbers. Answer with the translation only, no explanation.\n\n{s}"
            if d == "zh-en":
                return f"将以下文本翻译成英语，注意只需要输出翻译后的结果，不要额外解释：\n\n{s}"
            return f"Translate the following text into Chinese. Note that you should only output the translated result without any additional explanation:\n\n{s}"
        ask(prompt("zh-en", "你好"))  # warm-up (page in weights)
        per = {"zh-en": [], "en-zh": []}
        toks = []
        for d, s, r in rows:
            ms, h, u = ask(prompt(d, s))
            per[d].append((ms, h, r)); toks.append(u["completion_tokens"])
        print("completion tokens mean", statistics.mean(toks), "max", max(toks))
        stats(label, per)
    finally:
        os.killpg(p.pid, signal.SIGTERM)


def run_opus(threads, label):
    import ctranslate2
    from transformers import AutoTokenizer
    per = {"zh-en": [], "en-zh": []}
    for d in ("zh-en", "en-zh"):
        tok = AutoTokenizer.from_pretrained(f"{OPUS}/st-{d}")
        tr = ctranslate2.Translator(f"{OPUS}/opus-{d}", device="cpu", inter_threads=1, intra_threads=threads, compute_type="int8")
        def go(s):
            t = time.perf_counter()
            toks = tok.convert_ids_to_tokens(tok.encode(s))
            res = tr.translate_batch([toks], beam_size=4, max_decoding_length=256)
            h = tok.decode(tok.convert_tokens_to_ids(res[0].hypotheses[0]), skip_special_tokens=True)
            return (time.perf_counter() - t) * 1000, h
        go("你好" if d == "zh-en" else "Hello")
        for dd, s, r in rows:
            if dd == d:
                ms, h = go(s); per[d].append((ms, h, r))
    stats(label, per)


if sys.argv[1] == "llama":
    run_llama(sys.argv[2], int(sys.argv[3]), sys.argv[4])
else:
    run_opus(int(sys.argv[2]), sys.argv[3])
