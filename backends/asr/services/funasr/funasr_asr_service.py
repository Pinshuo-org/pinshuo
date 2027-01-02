#!/usr/bin/env python3
"""Fun-ASR-Nano local speech recognition service: runs Alibaba's Fun-ASR-Nano-2512 (the int8 build for sherpa-onnx) on local CPU and serves the API v1 speech service.

The sixth service alongside Doubao, iFlytek, local SenseVoice, Azure and Qwen3: the interface and session logic are identical to `local_asr_service.py` (this file reuses its `Service`,
recording and socket handling, and only swaps the recognition engine); the socket is at `$XDG_RUNTIME_DIR/funasr-asr-service/api.sock` (`FUNASR_ASR_SOCKET` overrides it).
It is a separate process with a separate model, so it can run resident alongside the other services and take part in side-by-side comparisons. No network; no audio is uploaded.

Usage:
  funasr_asr_service.py serve                 resident service (ready once the model is loaded)
  funasr_asr_service.py probe                 check parec, model files and sherpa-onnx
  funasr_asr_service.py status                query the running service
  funasr_asr_service.py listen [SECONDS]      record the microphone for a few seconds through the running service and print the result (default 5 seconds)
  funasr_asr_service.py transcribe FILE.wav   recognize one 16 kHz mono WAV directly, without the service, and print the result

Environment variables: FUNASR_ASR_BACKEND (sherpa or mlx, default sherpa), FUNASR_ASR_MODEL_DIR (model directory), FUNASR_ASR_THREADS (default 4, sherpa only), FUNASR_ASR_LANGUAGE (default empty, auto-detect),
FUNASR_ASR_DRAFT_INTERVAL (draft recognition interval in seconds, default 0 meaning no drafts), FUNASR_ASR_SOCKET, FUNASR_ASR_SOURCE (microphone device).
FUNASR_ASR_PROMPT (mlx only) replaces the whole system prompt (default 语音转写：); the mlx backend does not pass FUNASR_ASR_LANGUAGE into it.
"""
import json
import os
import re
import sys
import time
from pathlib import Path

# When run on its own (python -I), this file's directory is not added to sys.path automatically; to reuse local_asr_service.py from the same directory (container) or ../common (source tree), add both first
_HERE = os.path.dirname(os.path.abspath(__file__))
sys.path[:0] = [_HERE, os.path.join(_HERE, "..", "common")]

import local_asr_service as base  # noqa: E402
from local_asr_service import BYTES_PER_SECOND, SAMPLE_RATE, SpeechError  # noqa: E402

# The model holds 512 positions for the prompt, the audio (about 17 per second) and the text it writes: around 28 s the
# text is cut short and at 30 s it comes back empty. Keep every piece well under that; CHUNK_S + SEARCH_S must not exceed LONG_AUDIO_S.
LONG_AUDIO_S = base.LONG_AUDIO_S
MODEL_FILES = ("encoder_adaptor.int8.onnx", "llm.int8.onnx", "embedding.int8.onnx",
               "Qwen3-0.6B/tokenizer.json", "Qwen3-0.6B/vocab.json", "Qwen3-0.6B/merges.txt")
MLX_MODEL_FILES = ("config.json", "model.safetensors", "tokenizer.json")


# The model sometimes writes its training annotations into the transcript: breath, stress and silence marks, often with
# broken or doubled brackets ("<[breath]", "][strong>", "/sil"). A name counts only next to a bracket (or as "/sil"), so
# the spoken words "breath" and "strong" stay.
_MARK = (r"(?:[<\[\]]+/?(?:breath|brek|bre|strong|endash|asc|sil|noise|laughter|cough|sigh)(?![A-Za-z])[\]>]*"
         r"|(?<![A-Za-z0-9./])/sil(?![A-Za-z0-9/])"
         r"|<(?:\[\]|>))")  # what is left of a mark that lost its name
_MARKS = re.compile(rf"(?: *{_MARK})+ *", re.IGNORECASE)


def strip_marks(text):
    """Remove the annotation marks; a space stays only where two ASCII words would otherwise run together or were apart."""
    def gap(match):
        before, after = text[:match.start()][-1:], text[match.end():][:1]
        if not (before and after and before.isascii() and after.isascii()):
            return ""
        spaced = match[0].startswith(" ") or match[0].endswith(" ")
        return " " if spaced or (before.isalnum() and after.isalnum()) else ""
    return _MARKS.sub(gap, text).strip()


def backend_kind():
    kind = os.environ.get("FUNASR_ASR_BACKEND", "sherpa").strip().lower() or "sherpa"
    if kind not in ("sherpa", "mlx"):
        raise SpeechError("invalid_backend", f"FUNASR_ASR_BACKEND must be sherpa or mlx, got {kind!r}")
    return kind


def socket_path():
    override = os.environ.get("FUNASR_ASR_SOCKET", "").strip()
    if override:
        return Path(override)
    return Path(os.environ["XDG_RUNTIME_DIR"]) / "funasr-asr-service" / "api.sock"


def model_dir(backend=None):
    override = os.environ.get("FUNASR_ASR_MODEL_DIR", "").strip()
    if override:
        return Path(override)
    data = os.environ.get("XDG_DATA_HOME", "").strip() or str(Path.home() / ".local" / "share")
    kind = backend or os.environ.get("FUNASR_ASR_BACKEND", "sherpa").strip().lower() or "sherpa"
    subdir = "funasr-nano-mlx-4bit" if kind == "mlx" else "funasr-nano-int8"
    return Path(data) / "funasr-asr-service" / "models" / subdir


def num_threads():
    try:
        return max(1, int(os.environ.get("FUNASR_ASR_THREADS", "4")))
    except ValueError:
        return 4


def language():
    """Language passed to the model; an empty string means auto-detect (in testing, good enough for mixed Chinese and English)."""
    return os.environ.get("FUNASR_ASR_LANGUAGE", "").strip()


def draft_interval():
    try:
        return max(0.0, float(os.environ.get("FUNASR_ASR_DRAFT_INTERVAL", "0")))
    except ValueError:
        return 0.0


_FROM_ENV = object()  # default for the lang argument: read FUNASR_ASR_LANGUAGE; only an explicitly passed string overrides it


class FunAsrEngine:
    """sherpa-onnx pipeline for Fun-ASR-Nano. Input is 16 kHz mono s16le bytes; output is text."""

    def __init__(self, directory=None, threads=None, lang=_FROM_ENV):
        self.directory = Path(directory) if directory else model_dir()
        self.threads = threads or num_threads()
        self.language = language() if lang is _FROM_ENV else lang
        self.recognizer = None

    def missing_files(self):
        return [name for name in MODEL_FILES if not (self.directory / name).is_file()]

    def load(self):
        missing = self.missing_files()
        if missing:
            raise SpeechError("model_missing", f"{self.directory} lacks {', '.join(missing)}; run funasr-asr-install.sh")
        try:
            import sherpa_onnx
        except ImportError as error:
            raise SpeechError("sherpa_missing", str(error)) from None
        d = self.directory
        self.recognizer = sherpa_onnx.OfflineRecognizer.from_funasr_nano(
            encoder_adaptor=str(d / "encoder_adaptor.int8.onnx"), llm=str(d / "llm.int8.onnx"),
            embedding=str(d / "embedding.int8.onnx"), tokenizer=str(d / "Qwen3-0.6B"),
            num_threads=self.threads, language=self.language, itn=True, provider="cpu")
        self.transcribe(b"\0\0" * SAMPLE_RATE)  # warm up once so the first sentence is not slow

    def _chunk(self, samples):
        stream = self.recognizer.create_stream()
        stream.accept_waveform(SAMPLE_RATE, samples)
        self.recognizer.decode_stream(stream)
        return strip_marks(stream.result.text or "")

    def transcribe(self, pcm):
        import numpy as np
        samples = np.frombuffer(pcm, dtype="<i2").astype("float32") / 32768.0
        if len(samples) <= LONG_AUDIO_S * SAMPLE_RATE:
            return self._chunk(samples)
        edges = [0] + base.split_points(samples) + [len(samples)]
        return base.join_pieces(self._chunk(samples[a:b]) for a, b in zip(edges, edges[1:]))


def make_engine():
    kind = backend_kind()
    if kind == "mlx":
        return FunAsrMlxEngine()
    return FunAsrEngine()


# The whole system prompt of the MLX backend. mlx-audio appends an English instruction after its initial_prompt, and with
# that the model writes annotation marks into the transcript; with this line alone it writes plain text.
MLX_SYSTEM_PROMPT = "语音转写："


def prompt():
    return os.environ.get("FUNASR_ASR_PROMPT", "").strip() or MLX_SYSTEM_PROMPT


class FunAsrMlxEngine:
    """MLX (Apple Silicon Metal GPU) pipeline for Fun-ASR-Nano. Input is 16 kHz mono s16le bytes; output is text."""

    def __init__(self, directory=None, lang=_FROM_ENV, initial_prompt=_FROM_ENV):
        self.directory = Path(directory) if directory else model_dir("mlx")
        self.language = language() if lang is _FROM_ENV else lang
        self.prompt = prompt() if initial_prompt is _FROM_ENV else initial_prompt
        self.model = None

    def missing_files(self):
        return [name for name in MLX_MODEL_FILES if not (self.directory / name).is_file()]

    def load(self):
        missing = self.missing_files()
        if missing:
            raise SpeechError("model_missing", f"{self.directory} lacks {', '.join(missing)}")
        try:
            from mlx_audio.stt.models.funasr import Model
        except ImportError as error:
            raise SpeechError("mlx_missing", str(error)) from None
        self.model = Model.from_pretrained(str(self.directory))
        # Work around mlx-audio adding fragmented pieces of "<|endofspeech|>" / "</s>" (e.g. "<" and "</") as EOS tokens.
        tok = getattr(self.model, "_tokenizer", None)
        if tok is not None:
            added = tok.get_added_vocab()
            safe_eos = {added[t] for t in ("<|endoftext|>", "<|im_end|>") if t in added}
            if safe_eos:
                self.model._eos_token_ids = safe_eos
        # Replace the library's prompt builder, which has no option to leave its English instruction out.
        self.model._build_system_prompt = lambda *args, **kwargs: self.prompt
        self.transcribe(b"\0\0" * SAMPLE_RATE)  # warm up once so the first sentence is not slow

    def _chunk(self, samples):
        res = self.model.generate(samples, language=self.language or "auto")
        return strip_marks(res.text or "")

    def transcribe(self, pcm):
        import numpy as np
        samples = np.frombuffer(pcm, dtype="<i2").astype("float32") / 32768.0
        if len(samples) <= LONG_AUDIO_S * SAMPLE_RATE:
            return self._chunk(samples)
        edges = [0] + base.split_points(samples) + [len(samples)]
        return base.join_pieces(self._chunk(samples[a:b]) for a, b in zip(edges, edges[1:]))


def make_service():
    return base.Service(engine=make_engine(), recorder_factory=base.default_recorder_factory("FUNASR_ASR_SOURCE"),
                        draft_interval=draft_interval(), backend="funasr")


def serve():
    base.serve(path=socket_path(), service=make_service(), label="funasr-asr-service")


def transcribe_file(path):
    import wave
    with wave.open(path, "rb") as wav:
        if wav.getframerate() != SAMPLE_RATE or wav.getnchannels() != 1 or wav.getsampwidth() != 2:
            print("needs a 16 kHz mono 16-bit WAV", file=sys.stderr)
            return 2
        pcm = wav.readframes(wav.getnframes())
    engine = make_engine()
    engine.load()
    started = time.monotonic()
    text = engine.transcribe(pcm)
    print(f"[{len(pcm) / BYTES_PER_SECOND:.1f}s audio, recognized in {time.monotonic() - started:.2f}s]", file=sys.stderr)
    print(text)
    return 0


def probe():
    import shutil
    parec = "not needed (audio is pushed by the Gateway)" if base.audio_push_enabled() else shutil.which("parec")
    engine = make_engine()
    missing = engine.missing_files()
    if backend_kind() == "mlx":
        try:
            import mlx.core as mx
            import mlx_audio.stt.models.funasr  # noqa: F401
            runtime = f"mlx {mx.__version__} ({mx.default_device()})"
        except ImportError as error:
            runtime = f"mlx missing ({error})"
    else:
        try:
            import sherpa_onnx
            runtime = f"sherpa-onnx {sherpa_onnx.__version__}" + ("" if hasattr(sherpa_onnx.OfflineRecognizer, "from_funasr_nano") else "(too old, no Fun-ASR-Nano support)")
        except ImportError:
            runtime = "sherpa-onnx missing"
    print(f"parec: {parec or 'missing'}\nmodel: {engine.directory} ({'ready' if not missing else 'missing ' + ', '.join(missing)})\n"
          f"runtime: {runtime}\nlanguage: {engine.language or 'auto'}")
    return 0 if (parec and not missing and "missing" not in runtime and "too old" not in runtime) else 1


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
