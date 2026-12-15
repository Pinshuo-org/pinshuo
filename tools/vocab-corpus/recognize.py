#!/usr/bin/env python3
"""用本机已有的识别模型(sherpa-onnx,CPU)识别 synth.py 合成的音频,每个引擎写一个结果文件。

引擎:sensevoice(SenseVoice,同拼说的 `sensevoice` 后端用的模型)、funasr(Fun-ASR-Nano,同 `funasr` 后端)。
这两个都没有热词接口,所以这里的结果就是"引擎原样吐出的文字",后面再交给 Gateway 的词表修正去处理。
用法:python3 recognize.py --engine sensevoice --dir <synth.py 的输出目录>
结果:<目录>/results-<引擎>.jsonl,一行 {"clip","text"}。
"""
import argparse
import json
import os
import wave
from pathlib import Path

import numpy as np
import sherpa_onnx

SHARE = Path(os.environ.get("XDG_DATA_HOME", Path.home() / ".local/share"))


def load(engine, threads):
    if engine == "sensevoice":
        d = SHARE / "local-asr-service/models/sense-voice"
        return sherpa_onnx.OfflineRecognizer.from_sense_voice(
            model=str(d / "model.int8.onnx"), tokens=str(d / "tokens.txt"), num_threads=threads,
            use_itn=True, language="auto", provider="cpu")
    if engine == "funasr":
        d = SHARE / "funasr-asr-service/models/funasr-nano-int8"
        return sherpa_onnx.OfflineRecognizer.from_funasr_nano(
            encoder_adaptor=str(d / "encoder_adaptor.int8.onnx"), llm=str(d / "llm.int8.onnx"),
            embedding=str(d / "embedding.int8.onnx"), tokenizer=str(d / "Qwen3-0.6B"),
            num_threads=threads, language="", itn=True, provider="cpu")
    raise SystemExit(f"没有这个引擎:{engine}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--engine", required=True, choices=["sensevoice", "funasr"])
    ap.add_argument("--dir", required=True)
    ap.add_argument("--threads", type=int, default=4)
    args = ap.parse_args()
    d = Path(args.dir)
    recognizer = load(args.engine, args.threads)
    out = d / f"results-{args.engine}.jsonl"
    done = set()
    if out.exists():
        done = {json.loads(line)["clip"] for line in open(out, encoding="utf-8")}
    clips = [json.loads(line) for line in open(d / "clips.jsonl", encoding="utf-8")]
    with open(out, "a", encoding="utf-8") as f:
        for n, c in enumerate(clips):
            if c["clip"] in done:
                continue
            with wave.open(str(d / "wav" / f"{c['clip']}.wav")) as w:
                samples = np.frombuffer(w.readframes(w.getnframes()), dtype="<i2").astype("float32") / 32768.0
            stream = recognizer.create_stream()
            stream.accept_waveform(16000, samples)
            recognizer.decode_stream(stream)
            f.write(json.dumps({"clip": c["clip"], "text": (stream.result.text or "").strip()}, ensure_ascii=False) + "\n")
            f.flush()
            if n % 100 == 0:
                print(args.engine, n, "/", len(clips), flush=True)


if __name__ == "__main__":
    main()
