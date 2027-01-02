#!/usr/bin/env python3
"""Runs the models that could be embedded in a phone app over the synthetic corpus, one engine per process.

Engines: sensevoice, zh14m (streaming zipformer transducer, Chinese), ctczh (small streaming zipformer CTC, Chinese),
bilingual (small streaming zipformer transducer, Chinese and English), tinyasr (the decoder of backends/tinyasr).
--hotwords biases recognition with the corpus hotword list (zh14m, bilingual and tinyasr only).
Apple's recognizers are in apple_recognize.swift. Both write <dir>/ondevice/<name>.jsonl and <name>.meta.json.
score.py reads them. Results go in a subdirectory so that the Gateway replay test does not take them for more engines.

Usage: python ondevice.py --engine zh14m --dir <synth.py output> --models <dir with the unpacked archives> [--hotwords]
"""
import argparse
import json
import resource
import subprocess
import time
import wave
from pathlib import Path

HERE = Path(__file__).parent
MODELS = {
    "sensevoice": "sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17",
    "zh14m": "sherpa-onnx-streaming-zipformer-zh-14M-2023-02-23",
    "ctczh": "sherpa-onnx-streaming-zipformer-small-ctc-zh-int8-2025-04-01",
    "bilingual": "sherpa-onnx-streaming-zipformer-small-bilingual-zh-en-2023-02-16",
}


def hotword_list():
    path = HERE / "vocabulary/hotwords/corpus.txt"
    return [w.strip() for w in path.read_text(encoding="utf-8").splitlines() if w.strip() and not w.startswith("#")]


def read_pcm(path):
    with wave.open(str(path)) as w:
        return w.readframes(w.getnframes())


def sherpa(engine, models, threads, hotwords, workdir):
    """Returns (recognize(pcm) -> text, model files that would ship with an app)."""
    import numpy as np
    import sherpa_onnx
    name = MODELS[engine]
    d = models / name / name

    def samples(pcm):
        return np.frombuffer(pcm, dtype="<i2").astype("float32") / 32768.0

    if engine == "sensevoice":
        files = [d / "model.int8.onnx", d / "tokens.txt"]
        rec = sherpa_onnx.OfflineRecognizer.from_sense_voice(
            model=str(files[0]), tokens=str(files[1]), num_threads=threads, use_itn=True, language="auto")

        def run(pcm):
            stream = rec.create_stream()
            stream.accept_waveform(16000, samples(pcm))
            rec.decode_stream(stream)
            return stream.result.text

        return run, files

    if engine == "ctczh":
        files = [d / "model.int8.onnx", d / "tokens.txt"]
        rec = sherpa_onnx.OnlineRecognizer.from_zipformer2_ctc(
            model=str(files[0]), tokens=str(files[1]), num_threads=threads)
    else:
        # Only the encoder is int8: with the int8 decoder and joiner the bilingual model cuts sentences off midway.
        files = [d / f"{part}.onnx" for part in ("encoder-epoch-99-avg-1.int8", "decoder-epoch-99-avg-1",
                                                 "joiner-epoch-99-avg-1")]
        files.append(d / "tokens.txt")
        extra = {}
        if hotwords:
            lines = hotword_list()
            if engine == "bilingual":
                # The model's English tokens are upper case; sherpa-onnx wants the BPE pieces as a text table.
                import sentencepiece
                bpe = sentencepiece.SentencePieceProcessor(model_file=str(d / "bpe.model"))
                vocab = workdir / "bpe.vocab"
                vocab.write_text("".join(f"{bpe.id_to_piece(i)}\t{bpe.get_score(i)}\n" for i in range(bpe.get_piece_size())),
                                 encoding="utf-8")
                # One word the model cannot spell makes sherpa-onnx drop the whole list, so leave those out.
                tokens = {row.split()[0] for row in (d / "tokens.txt").read_text(encoding="utf-8").splitlines() if row}

                def spellable(word):
                    return all(piece in tokens for part in word.split() for piece in
                               (bpe.encode(part, out_type=str) if part.isascii() else part))

                lines = [w.upper() for w in lines if spellable(w.upper())]
                print("hotwords used:", len(lines), "of", len(hotword_list()))
                extra = {"modeling_unit": "cjkchar+bpe", "bpe_vocab": str(vocab)}
            else:
                lines = [w for w in lines if not any(c.isascii() and c.isalpha() for c in w)]
                extra = {"modeling_unit": "cjkchar"}
            hot = workdir / f"hotwords-{engine}.txt"
            hot.write_text("\n".join(lines) + "\n", encoding="utf-8")
            extra.update(decoding_method="modified_beam_search", hotwords_file=str(hot), hotwords_score=1.5)
        rec = sherpa_onnx.OnlineRecognizer.from_transducer(
            tokens=str(files[3]), encoder=str(files[0]), decoder=str(files[1]), joiner=str(files[2]),
            num_threads=threads, **extra)

    def run(pcm):
        stream = rec.create_stream()
        stream.accept_waveform(16000, samples(pcm))
        stream.accept_waveform(16000, np.zeros(32000, dtype="float32"))  # flush the streaming model's look-ahead
        stream.input_finished()
        while rec.is_ready(stream):
            rec.decode_stream(stream)
        return rec.get_result(stream)

    return run, files


def tinyasr(models, threads, hotwords):
    binary = HERE.parents[1] / "backends/tinyasr/target/release/pinshuo-tinyasr-decode"
    files = [models / "zh.tzf", models / "silero_vad.onnx"]
    proc = subprocess.Popen([str(binary), str(files[0]), str(files[1]), str(threads)],
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE)

    def reply():
        line = proc.stdout.readline().decode()
        if not line:
            raise SystemExit("the tinyasr decoder exited")
        return line.rstrip("\n")

    assert reply() == "ready"
    if hotwords:
        words = hotword_list()
        proc.stdin.write(f"words {len(words)}\n{chr(10).join(words)}\n".encode())
        proc.stdin.flush()
        reply()

    def run(pcm):
        proc.stdin.write(f"pcm {len(pcm)}\n".encode() + pcm)
        proc.stdin.flush()
        return reply().removeprefix("ok").strip()

    def close():
        proc.stdin.close()
        proc.wait()

    return run, files, close


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--engine", required=True, choices=[*MODELS, "tinyasr"])
    ap.add_argument("--dir", required=True, type=Path)
    ap.add_argument("--models", required=True, type=Path, help="unpacked archives; for tinyasr, the directory with zh.tzf")
    ap.add_argument("--threads", type=int, default=2)
    ap.add_argument("--hotwords", action="store_true")
    args = ap.parse_args()
    if args.hotwords and args.engine in ("sensevoice", "ctczh"):
        raise SystemExit(f"{args.engine} has no hotword interface here")
    out = args.dir / "ondevice"
    out.mkdir(exist_ok=True)
    name = args.engine + ("+hotwords" if args.hotwords else "")
    close = None
    if args.engine == "tinyasr":
        run, files, close = tinyasr(args.models, args.threads, args.hotwords)
    else:
        run, files = sherpa(args.engine, args.models, args.threads, args.hotwords, out)
    clips = [json.loads(line) for line in open(args.dir / "clips.jsonl", encoding="utf-8")]
    seconds = audio = 0.0
    with open(out / f"{name}.jsonl", "w", encoding="utf-8") as f:
        for clip in clips:
            pcm = read_pcm(args.dir / "wav" / f"{clip['clip']}.wav")
            start = time.perf_counter()
            text = run(pcm).strip()
            seconds += time.perf_counter() - start
            audio += len(pcm) / 32000
            f.write(json.dumps({"clip": clip["clip"], "text": text}, ensure_ascii=False) + "\n")
    if close:
        close()
    # ru_maxrss is in bytes on macOS and KiB on Linux.
    who = resource.RUSAGE_CHILDREN if args.engine == "tinyasr" else resource.RUSAGE_SELF
    rss = resource.getrusage(who).ru_maxrss / (1 if __import__("sys").platform == "darwin" else 1 / 1024)
    meta = {"model_mb": round(sum(p.stat().st_size for p in files) / 1e6, 1), "peak_mb": round(rss / 1e6),
            "rtf": round(seconds / audio, 3), "threads": args.threads}
    (out / f"{name}.meta.json").write_text(json.dumps(meta), encoding="utf-8")
    print(name, meta)


if __name__ == "__main__":
    main()
