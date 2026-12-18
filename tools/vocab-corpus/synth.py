#!/usr/bin/env python3
"""Synthesizes every pronunciation of every sentence in corpus.jsonl into speech, saved as 16 kHz mono wav. Two synthesizers:
- `melo`: sherpa-onnx's MeloTTS bilingual Chinese/English model (local, CPU). English words missing from the lexicon are spelled out letter by letter, so audio for English proper names sounds unnatural.
  Model: https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-melo-tts-zh_en.tar.bz2
- `edge`: edge-tts (Microsoft Edge's online read-aloud; needs a network connection; the sentences are synthetic and contain no private data). A Chinese voice reads the mixed Chinese/English sentences, and English words are read word by word.
  `--voices` defaults to zh-CN-XiaoxiaoNeural and zh-CN-YunxiNeural (a female and a male voice).

Dependencies: numpy, ffmpeg (resampling); melo needs sherpa-onnx, edge needs edge-tts.
Usage:
  python3 synth.py --tts melo --corpus corpus.jsonl --model-dir <extracted directory> --out <output directory> [--speeds 0.95,1.1]
  python3 synth.py --tts edge --corpus corpus.jsonl --out <output directory> [--voices zh-CN-XiaoxiaoNeural,zh-CN-YunxiNeural]
The output directory holds `wav/*.wav` and `clips.jsonl` (one clip per line: clip, id, spoken text, voice or speed).
The synthetic voices are limited and clean-sounding, and **do not represent real people**; see the limitations in the README.
"""
import argparse
import asyncio
import json
import subprocess
import wave
from pathlib import Path


def to_16k(src: Path, dst: Path):
    """Resamples to 16 kHz mono and pads 0.3 seconds of silence at each end (the recognition service receives just the recording between press and release)."""
    subprocess.run(["ffmpeg", "-y", "-loglevel", "error", "-i", str(src), "-af",
                    "adelay=300:all=1,apad=pad_dur=0.3", "-ar", "16000", "-ac", "1", str(dst)], check=True)


def melo_synth(args, jobs):
    import numpy as np
    import sherpa_onnx
    m = Path(args.model_dir)
    config = sherpa_onnx.OfflineTtsConfig(
        model=sherpa_onnx.OfflineTtsModelConfig(
            vits=sherpa_onnx.OfflineTtsVitsModelConfig(
                model=str(m / "model.onnx"), lexicon=str(m / "lexicon.txt"),
                tokens=str(m / "tokens.txt"), dict_dir=str(m / "dict")),
            num_threads=args.threads),
        rule_fsts=",".join(str(m / n) for n in ["date.fst", "phone.fst", "number.fst", "new_heteronym.fst"]))
    tts = sherpa_onnx.OfflineTts(config)
    for n, (clip, say, speed, _voice, wav) in enumerate(jobs):
        if wav.exists():
            continue
        audio = tts.generate(say, sid=0, speed=speed)
        pcm = (np.clip(np.array(audio.samples, dtype=np.float32), -1, 1) * 32767).astype("<i2")
        raw = wav.with_suffix(".raw.wav")
        with wave.open(str(raw), "wb") as w:
            w.setnchannels(1)
            w.setsampwidth(2)
            w.setframerate(audio.sample_rate)
            w.writeframes(pcm.tobytes())
        to_16k(raw, wav)
        raw.unlink()
        if n % 100 == 0:
            print("synthesized", n, "/", len(jobs), flush=True)


def edge_synth(args, jobs):
    import edge_tts

    async def one(sem, clip, say, voice, wav):
        if wav.exists():
            return
        async with sem:
            for attempt in range(4):
                try:
                    mp3 = wav.with_suffix(".mp3")
                    await edge_tts.Communicate(say, voice).save(str(mp3))
                    to_16k(mp3, wav)
                    mp3.unlink()
                    return
                except Exception as error:  # occasional network failure; retry
                    if attempt == 3:
                        print("giving up", clip, error, flush=True)
                    await asyncio.sleep(1 + attempt)

    async def run():
        sem = asyncio.Semaphore(args.concurrency)
        await asyncio.gather(*(one(sem, c, s, v, w) for c, s, _sp, v, w in jobs))

    asyncio.run(run())


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--tts", choices=["melo", "edge"], default="melo")
    ap.add_argument("--corpus", required=True)
    ap.add_argument("--model-dir", help="melo model directory")
    ap.add_argument("--out", required=True)
    ap.add_argument("--speeds", default="0.95,1.1", help="melo speaking speed")
    ap.add_argument("--voices", default="zh-CN-XiaoxiaoNeural,zh-CN-YunxiNeural", help="edge voices")
    ap.add_argument("--threads", type=int, default=4)
    ap.add_argument("--concurrency", type=int, default=6)
    args = ap.parse_args()
    out = Path(args.out)
    (out / "wav").mkdir(parents=True, exist_ok=True)
    variants = ([(float(x), "") for x in args.speeds.split(",")] if args.tts == "melo"
                else [(1.0, v) for v in args.voices.split(",")])
    rows = [json.loads(line) for line in open(args.corpus, encoding="utf-8")]
    jobs, clips = [], []
    for row in rows:
        for v, say in enumerate(row["say"]):
            for k, (speed, voice) in enumerate(variants):
                clip = f"{row['id']}-s{v}-v{k}"
                jobs.append((clip, say, speed, voice, out / "wav" / f"{clip}.wav"))
                clips.append({"clip": clip, "id": row["id"], "say": say, "speed": speed, "voice": voice})
    (melo_synth if args.tts == "melo" else edge_synth)(args, jobs)
    missing = [c["clip"] for c, j in zip(clips, jobs) if not j[4].exists()]
    clips = [c for c, j in zip(clips, jobs) if j[4].exists()]
    with open(out / "clips.jsonl", "w", encoding="utf-8") as f:
        for c in clips:
            f.write(json.dumps(c, ensure_ascii=False) + "\n")
    print("total", len(clips), "clips, missing", len(missing))


if __name__ == "__main__":
    main()
