#!/usr/bin/env python3
"""把 corpus.jsonl 里每个句子的每种念法合成成语音,存成 16 kHz 单声道 wav。两种合成器:
- `melo`:sherpa-onnx 的 MeloTTS 中英双语模型(本地、CPU)。词典里没有的英文词会逐字母拼读,英文专名的音频不自然。
  模型:https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-melo-tts-zh_en.tar.bz2
- `edge`:edge-tts(微软 Edge 的在线朗读,需要联网;句子是合成的,不含隐私),中文音色念中英混合的句子,英文词按词读。
  `--voices` 默认 zh-CN-XiaoxiaoNeural 和 zh-CN-YunxiNeural(女声、男声)。

依赖:numpy、ffmpeg(重采样);melo 要 sherpa-onnx,edge 要 edge-tts。
用法:
  python3 synth.py --tts melo --corpus corpus.jsonl --model-dir <解压后的目录> --out <输出目录> [--speeds 0.95,1.1]
  python3 synth.py --tts edge --corpus corpus.jsonl --out <输出目录> [--voices zh-CN-XiaoxiaoNeural,zh-CN-YunxiNeural]
输出目录里有 `wav/*.wav` 和 `clips.jsonl`(一行一个音频:clip、id、说的文字、音色或语速)。
合成语音音色有限、发音干净,**不能代表真人**;见 README 的局限。
"""
import argparse
import asyncio
import json
import subprocess
import wave
from pathlib import Path


def to_16k(src: Path, dst: Path):
    """重采样到 16 kHz 单声道,前后各补 0.3 秒静音(识别服务拿到的就是按下到松开之间的录音)。"""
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
            print("合成", n, "/", len(jobs), flush=True)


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
                except Exception as error:  # 网络偶发失败,重试
                    if attempt == 3:
                        print("放弃", clip, error, flush=True)
                    await asyncio.sleep(1 + attempt)

    async def run():
        sem = asyncio.Semaphore(args.concurrency)
        await asyncio.gather(*(one(sem, c, s, v, w) for c, s, _sp, v, w in jobs))

    asyncio.run(run())


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--tts", choices=["melo", "edge"], default="melo")
    ap.add_argument("--corpus", required=True)
    ap.add_argument("--model-dir", help="melo 的模型目录")
    ap.add_argument("--out", required=True)
    ap.add_argument("--speeds", default="0.95,1.1", help="melo 的语速")
    ap.add_argument("--voices", default="zh-CN-XiaoxiaoNeural,zh-CN-YunxiNeural", help="edge 的音色")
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
    print("共", len(clips), "个音频,缺", len(missing))


if __name__ == "__main__":
    main()
