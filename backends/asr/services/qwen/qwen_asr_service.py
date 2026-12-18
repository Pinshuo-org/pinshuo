#!/usr/bin/env python3
"""Qwen3-ASR local speech recognition service: runs Qwen3-ASR-0.6B (ONNX, int8 decoder) on local CPU and serves the API v1 speech service.

The fifth service alongside Doubao, iFlytek, local SenseVoice and Azure: the interface and session logic are identical to `local_asr_service.py` (this file reuses its `Service`,
recording and socket handling, and only swaps the recognition engine); the socket is at `$XDG_RUNTIME_DIR/qwen-asr-service/api.sock` (`QWEN_ASR_SOCKET` overrides it).
Unlike SenseVoice, it is a separate process with a separate model, so the two can run resident at the same time and take part in side-by-side comparisons. No network; no audio is uploaded.

Usage:
  qwen_asr_service.py serve                 resident service (ready once the model is loaded)
  qwen_asr_service.py probe                 check parec, model files and onnxruntime
  qwen_asr_service.py status                query the running service
  qwen_asr_service.py listen [SECONDS]      record the microphone for a few seconds through the running service and print the result (default 5 seconds)
  qwen_asr_service.py transcribe FILE.wav   recognize one 16 kHz mono WAV directly, without the service, and print the result

Environment variables: QWEN_ASR_MODEL_DIR (model directory), QWEN_ASR_THREADS (default 4), QWEN_ASR_LANGUAGE (default Chinese; auto for auto-detect),
QWEN_ASR_DRAFT_INTERVAL (draft recognition interval in seconds, default 0 meaning no drafts), QWEN_ASR_SOCKET, QWEN_ASR_SOURCE (microphone device).
"""
import json
import os
import sys
import time
from pathlib import Path

# When run on its own (python -I), this file's directory is not added to sys.path automatically; to reuse local_asr_service.py from the same directory, add it first
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import local_asr_service as base  # noqa: E402
from local_asr_service import BYTES_PER_SECOND, SAMPLE_RATE, SpeechError  # noqa: E402

LONG_AUDIO_S = 40.0  # the model handles at most about 45 seconds at a time; longer recordings are split at silences and recognized piece by piece
CHUNK_S = 30


def socket_path():
    override = os.environ.get("QWEN_ASR_SOCKET", "").strip()
    if override:
        return Path(override)
    return Path(os.environ["XDG_RUNTIME_DIR"]) / "qwen-asr-service" / "api.sock"


def model_dir():
    override = os.environ.get("QWEN_ASR_MODEL_DIR", "").strip()
    if override:
        return Path(override)
    data = os.environ.get("XDG_DATA_HOME", "").strip() or str(Path.home() / ".local" / "share")
    return Path(data) / "qwen-asr-service" / "models" / "qwen3-asr-0.6b"


def num_threads():
    try:
        return max(1, int(os.environ.get("QWEN_ASR_THREADS", "4")))
    except ValueError:
        return 4


def language():
    """Language passed to the model. Defaults to a fixed Chinese: auto-detection sometimes ends right at the start of a sentence (the whole sentence comes back blank), while fixed Chinese reliably recognizes mixed-in English."""
    value = os.environ.get("QWEN_ASR_LANGUAGE", "Chinese").strip()
    return None if value.lower() in ("", "auto") else value


def draft_interval():
    try:
        return max(0.0, float(os.environ.get("QWEN_ASR_DRAFT_INTERVAL", "0")))
    except ValueError:
        return 0.0


_FROM_ENV = object()  # default for the lang argument: read QWEN_ASR_LANGUAGE; only an explicit None means auto-detect


class QwenAsrEngine:
    """ONNX pipeline for Qwen3-ASR-0.6B (the onnx_inference.py in the model directory). Input is 16 kHz mono s16le bytes; output is text."""

    def __init__(self, directory=None, threads=None, lang=_FROM_ENV):
        self.directory = Path(directory) if directory else model_dir()
        self.threads = threads or num_threads()
        self.language = language() if lang is _FROM_ENV else lang
        self.pipeline = None
        self.module = None

    def missing_files(self):
        wanted = ("onnx_inference.py", "onnx_models/tokenizer.json", "onnx_models/encoder_conv.onnx",
                  "onnx_models/encoder_transformer.onnx", "onnx_models/decoder_init.int8.onnx",
                  "onnx_models/decoder_step.int8.onnx", "onnx_models/embed_tokens.bin")
        return [name for name in wanted if not (self.directory / name).is_file()]

    def load(self):
        missing = self.missing_files()
        if missing:
            raise SpeechError("model_missing", f"{self.directory} lacks {', '.join(missing)}; run qwen-asr-install.sh")
        try:
            sys.path.insert(0, str(self.directory))
            import onnx_inference
        except ImportError as error:
            raise SpeechError("runtime_missing", str(error)) from None
        self.module = onnx_inference
        self.pipeline = onnx_inference.OnnxAsrPipeline(str(self.directory / "onnx_models"), num_threads=self.threads)
        self.transcribe(b"\0\0" * SAMPLE_RATE)  # warm up once so the first sentence is not slow

    def _chunk(self, wav):
        return (self.pipeline._transcribe_chunk(wav, self.language).get("text") or "").strip()

    def transcribe(self, pcm):
        import numpy as np
        wav = np.frombuffer(pcm, dtype="<i2").astype("float32") / 32768.0
        if len(wav) <= LONG_AUDIO_S * SAMPLE_RATE:
            return self._chunk(wav)
        points = self.module.find_silence_split_points(wav, target_sec=CHUNK_S)
        edges = [0] + list(points) + [len(wav)]
        texts = [self._chunk(wav[edges[i]:edges[i + 1]]) for i in range(len(edges) - 1)]
        return " ".join(text for text in texts if text)


def make_service():
    return base.Service(engine=QwenAsrEngine(), recorder_factory=base.default_recorder_factory("QWEN_ASR_SOURCE"),
                        draft_interval=draft_interval(), backend="qwen")


def serve():
    base.serve(path=socket_path(), service=make_service(), label="qwen-asr-service")


def transcribe_file(path):
    import wave
    with wave.open(path, "rb") as wav:
        if wav.getframerate() != SAMPLE_RATE or wav.getnchannels() != 1 or wav.getsampwidth() != 2:
            print("needs a 16 kHz mono 16-bit WAV", file=sys.stderr)
            return 2
        pcm = wav.readframes(wav.getnframes())
    engine = QwenAsrEngine()
    engine.load()
    started = time.monotonic()
    text = engine.transcribe(pcm)
    print(f"[{len(pcm) / BYTES_PER_SECOND:.1f}s audio, recognized in {time.monotonic() - started:.2f}s]", file=sys.stderr)
    print(text)
    return 0


def probe():
    import shutil
    parec = shutil.which("parec")
    engine = QwenAsrEngine()
    missing = engine.missing_files()
    runtime = []
    for name in ("onnxruntime", "librosa", "tokenizers"):
        try:
            __import__(name)
            runtime.append(f"{name} installed")
        except ImportError:
            runtime.append(f"{name} missing")
    print(f"parec: {parec or 'missing'}\nmodel: {engine.directory} ({'ready' if not missing else 'missing ' + ', '.join(missing)})\n"
          f"runtime: {'; '.join(runtime)}\nlanguage: {engine.language or 'auto'}")
    return 0 if (parec and not missing and not any("missing" in item for item in runtime)) else 1


def main(argv):
    command = argv[1] if len(argv) > 1 else "serve"
    if command == "serve":
        serve()
        return 0
    if command == "probe":
        return probe()
    if command == "status":
        try:
            print(json.dumps(base.client_call("status", socket_file=socket_path()), ensure_ascii=False))
            return 0
        except (OSError, SpeechError) as error:
            print(json.dumps({"state": "stopped", "error": str(error)}, ensure_ascii=False))
            return 1
    if command == "listen":
        return base.listen_once(float(argv[2]) if len(argv) > 2 else 5.0, socket_file=socket_path())
    if command == "transcribe" and len(argv) > 2:
        return transcribe_file(argv[2])
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
