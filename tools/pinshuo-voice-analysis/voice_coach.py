#!/usr/bin/env python3
"""Offline English speaking practice over explicitly selected short WAV clips."""

import argparse
import base64
import html
import io
import os
import re
import sys
import wave
from pathlib import Path

from voice_analysis import EN_RATE, LONG_PAUSE_S, MIN_ACTIVE_S, RATE, acoustics, speaking_rate

MAX_SECONDS = 30
MAX_CLIPS = 12  # The self-contained report embeds the replay audio.
ENGLISH_WORD = re.compile(r"[A-Za-z]+(?:['’][A-Za-z]+)*")
CJK = re.compile(r"[\u3400-\u9fff\U00020000-\U000323af]")
FILLER = re.compile(r"\b(?:um+|uh+|you know|i mean)\b", re.IGNORECASE)
VAGUE = re.compile(r"\b(?:stuff|some things|and whatever)\b", re.IGNORECASE)


def read_pcm(path):
    if not path.is_file():
        raise ValueError(f"{path.name}: expected a local WAV file")
    try:
        with wave.open(str(path), "rb") as src:
            if (src.getnchannels(), src.getsampwidth(), src.getframerate()) != (1, 2, RATE):
                raise ValueError(f"{path.name}: expected 16 kHz, mono, 16-bit PCM WAV")
            frames = src.getnframes()
            if not 0 < frames <= MAX_SECONDS * RATE:
                raise ValueError(f"{path.name}: expected audio no longer than {MAX_SECONDS} seconds")
            pcm = src.readframes(frames)
    except (EOFError, wave.Error) as error:
        raise ValueError(f"{path.name}: invalid PCM WAV") from error
    if len(pcm) != 2 * frames:
        raise ValueError(f"{path.name}: truncated WAV")
    return pcm


def recognizer(model_dir):
    import numpy as np
    from qwen_asr_service import QwenAsrEngine, SpeechError

    engine = QwenAsrEngine(directory=model_dir, threads=4, lang=None)
    try:
        engine.load()
    except SpeechError as error:
        raise RuntimeError(error.detail or error.reason) from error

    def transcribe(pcm):
        samples = np.frombuffer(pcm, dtype="<i2").astype("float32") / 32768
        # The backend's text-only wrapper drops the source-language tag.
        result = engine.pipeline._transcribe_chunk(samples, None)
        return result["language"], result["text"].strip()

    return transcribe


def language(lang, text):
    latin, han = ENGLISH_WORD.findall(text), CJK.search(text)
    if latin and han:
        return "mixed"
    if lang == "Chinese" and han:
        return "zh"
    if lang == "English" and len(latin) >= 4 and not han:
        return "en"
    return "unknown"


def pitch_span(pcm):
    """Middle 80% pitch span in semitones; absent when too few frames are periodic."""
    import numpy as np

    samples = np.frombuffer(pcm, dtype="<i2").astype("float64") / 32768
    size = RATE * 40 // 1000
    lags = np.arange(RATE // 450, RATE // 70 + 1)
    pitches = []
    for start in range(0, len(samples) - size + 1, size):
        frame = samples[start : start + size]
        frame = frame - frame.mean()
        power = np.r_[0.0, np.cumsum(frame * frame)]
        if power[-1] / size < 0.003**2:
            continue
        denominator = np.sqrt(power[size - lags] * (power[-1] - power[lags]))
        correlation = np.correlate(frame, frame, mode="full")[size - 1 + lags]
        scores = np.divide(correlation, denominator, out=np.zeros_like(denominator), where=denominator > 0)
        peaks = np.flatnonzero((scores[1:-1] > scores[:-2]) & (scores[1:-1] >= scores[2:])) + 1
        if peaks.size:
            strong = peaks[scores[peaks] >= max(0.75, 0.92 * scores[peaks].max())]
            if strong.size:
                pitches.append(RATE / lags[strong[0]])
    if len(pitches) < 10:
        return None
    low, high = np.percentile(pitches, [10, 90])
    return round(12 * np.log2(high / low), 1)


def review(pcm, transcribe, work=False):
    sound = acoustics(pcm)
    if sound["active_s"] < MIN_ACTIVE_S or sound["voiced_s"] < 1 or sound["clipping_ratio"] >= 0.02:
        return "poor-audio", "", [], []
    tag, text = transcribe(pcm)
    spoken = language(tag, text)
    if spoken != "en":
        return spoken, text, [], []

    rate = speaking_rate(text, sound["active_s"])
    wpm = rate[0] if rate else None
    span = pitch_span(pcm)
    metrics = [("句中最长停顿", f'{sound["longest_pause_s"]:g} 秒')]
    if wpm is not None:
        metrics.append(("估算语速（含句中停顿）", f"{wpm:g} 词/分钟"))
    if span is not None:
        metrics.append(("音高跨度（中间 80%）", f"{span:g} 半音"))

    if sound["longest_pause_s"] >= LONG_PAUSE_S:
        delivery = "回放最长停顿附近的内容。再说一遍，把停顿放在两个意思之间，别切断同一组词。"
    elif wpm is not None and wpm > EN_RATE[1]:
        delivery = "重说时把长句拆成两段，在每段的关键词后留一小拍。"
    elif wpm is not None and wpm < EN_RATE[0]:
        delivery = "下一遍先连贯地说完一个短分句，再停下来想下一句。"
    elif span is not None and span < 3:
        delivery = "挑一个最重要的词，下一遍把它稍微拉长或提高一点，再回放对比。"
    else:
        delivery = "先回放，挑一个听者最该记住的词，再说一遍，只调整这个词的重音。"

    if work and (match := VAGUE.search(text)):
        wording = f"如果原话确实用了「{match[0]}」，下一遍把它换成具体的交付物或行动。"
    elif len(FILLER.findall(text)) >= 2:
        wording = "如果回放确认有重复的填充词，下一遍选一处，用短停顿代替它。"
    elif work:
        wording = "下一遍先说结论；如果要请对方行动，再说清谁在什么时候做什么。"
    else:
        wording = "下一遍试着用第一句说清主旨，再用一句话补充一个具体例子。"
    return spoken, text, metrics, [delivery, wording]


LABELS = {
    "en": "英语练习",
    "zh": "中文：保留原文，不给英语反馈",
    "mixed": "检测到中英混说：保留原文，不给英语反馈",
    "unknown": "语种或转写不够明确：不给英语反馈",
    "poor-audio": "录音太短、有效语音太少或削波严重：请重录",
}


def section(path, pcm, result):
    spoken, text, metrics, tips = result
    with io.BytesIO() as buffer:
        with wave.open(buffer, "wb") as audio:
            audio.setparams((1, 2, RATE, 0, "NONE", "not compressed"))
            audio.writeframes(pcm)
        encoded = base64.b64encode(buffer.getvalue()).decode("ascii")
    name = html.escape(path.name)
    transcript = f'<h3>原语转写（请对照录音）</h3><p lang="{spoken if spoken in ("en", "zh") else ""}" dir="auto">{html.escape(text)}</p>' if text else ""
    details = "".join(f"<dt>{label}</dt><dd>{value}</dd>" for label, value in metrics)
    advice = "".join(f"<li>{html.escape(tip)}</li>" for tip in tips)
    feedback = f"<dl>{details}</dl><h3>下一遍怎么练</h3><ol>{advice}</ol>" if tips else ""
    return (
        f'<section data-language="{spoken}"><h2>{name}</h2><p>{LABELS[spoken]}</p>'
        f'<audio aria-label="回放 {name}" controls preload="none" src="data:audio/wav;base64,{encoded}"></audio>'
        f"{transcript}{feedback}</section>\n"
    )


PAGE = """<!doctype html>
<html lang="zh-CN"><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; media-src data:; style-src 'unsafe-inline'">
<title>拼说 · 离线口语练习</title>
<style>
  :root { color-scheme: light dark; }
  body { max-width: 46rem; margin: 2rem auto; padding: 0 1rem; font: 1rem/1.6 system-ui, sans-serif; }
  audio { width: 100%; }
  section { border-top: 1px solid; padding: 1rem 0; }
</style>
<main><h1>拼说 · 离线口语练习</h1>
<p>先听原录音，再读转写，挑一条建议重说一遍。语速受识别准确性影响；音高跨度不是发音分，也不代表英语水平。</p>
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model-dir", type=Path, required=True, help="installed Qwen3-ASR model directory")
    parser.add_argument("--out", type=Path, required=True, help="new private HTML report with embedded audio")
    parser.add_argument("--work", action="store_true", help="give wording suggestions for workplace speech")
    parser.add_argument("wav", type=Path, nargs="+", help="selected 16 kHz mono PCM WAV clips")
    args = parser.parse_args()
    if len(args.wav) > MAX_CLIPS:
        parser.error(f"select at most {MAX_CLIPS} clips")
    try:
        clips = [(path, read_pcm(path)) for path in args.wav]
        transcribe = recognizer(args.model_dir)
        content = "".join(section(path, pcm, review(pcm, transcribe, args.work)) for path, pcm in clips)
        fd = os.open(args.out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as report:
            report.write(PAGE + content + "</main></html>\n")
    except (ImportError, OSError, RuntimeError, ValueError) as error:
        print(f"voice coach: {error}", file=sys.stderr)
        return 1
    print(f"Open the local report: {args.out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
