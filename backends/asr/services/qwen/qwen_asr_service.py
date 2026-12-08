#!/usr/bin/env python3
"""Qwen3-ASR 本地语音识别服务：用本机 CPU 运行 Qwen3-ASR-0.6B（ONNX，解码器 int8），对外提供 API v1 语音服务。

和豆包、讯飞、本地 SenseVoice、Azure 服务并列的第五路：接口和会话逻辑与 `local_asr_service.py` 完全相同（本文件复用它的 `Service`、
录音和 socket 处理，只换识别引擎），socket 在 `$XDG_RUNTIME_DIR/qwen-asr-service/api.sock`（`QWEN_ASR_SOCKET` 可覆盖）。
和 SenseVoice 不同的是：它是另一个进程、另一个模型，两路可以同时常驻、同时参与多路对比。不联网，不上传任何音频。

用法：
  qwen_asr_service.py serve                 常驻服务（加载模型后就绪）
  qwen_asr_service.py probe                 检查 parec、模型文件和 onnxruntime
  qwen_asr_service.py status                查询正在运行的服务
  qwen_asr_service.py listen [SECONDS]      通过正在运行的服务录麦克风若干秒并打印结果（默认 5 秒）
  qwen_asr_service.py transcribe FILE.wav   不经服务，直接识别一个 16 kHz 单声道 WAV 并打印结果

环境变量：QWEN_ASR_MODEL_DIR（模型目录）、QWEN_ASR_THREADS（默认 4）、QWEN_ASR_LANGUAGE（默认 Chinese；auto 为自动检测）、
QWEN_ASR_DRAFT_INTERVAL（草稿识别间隔秒数，默认 0 即不做草稿）、QWEN_ASR_SOCKET、QWEN_ASR_SOURCE（麦克风设备）。
"""
import json
import os
import sys
import time
from pathlib import Path

# 单独运行（python -I）时不会自动把本文件所在目录放进 sys.path，复用同目录的 local_asr_service.py 要先加上
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import local_asr_service as base  # noqa: E402
from local_asr_service import BYTES_PER_SECOND, SAMPLE_RATE, SpeechError  # noqa: E402

LONG_AUDIO_S = 40.0  # 模型一次最多处理约 45 秒；更长的录音在静音处切开再逐段识别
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
    """传给模型的语言。默认固定 Chinese：自动检测偶尔在句首直接结束（整句空白），而固定中文能稳定识别夹杂的英文。"""
    value = os.environ.get("QWEN_ASR_LANGUAGE", "Chinese").strip()
    return None if value.lower() in ("", "auto") else value


def draft_interval():
    try:
        return max(0.0, float(os.environ.get("QWEN_ASR_DRAFT_INTERVAL", "0")))
    except ValueError:
        return 0.0


_FROM_ENV = object()  # lang 参数的缺省值：读 QWEN_ASR_LANGUAGE；显式传 None 才是自动检测


class QwenAsrEngine:
    """Qwen3-ASR-0.6B 的 ONNX 流水线（模型目录里的 onnx_inference.py）。输入 16 kHz 单声道 s16le 字节，输出文本。"""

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
        self.transcribe(b"\0\0" * SAMPLE_RATE)  # 预热一次，第一句不再慢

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
    return base.Service(engine=QwenAsrEngine(), recorder_factory=lambda: base.ParecRecorder(os.environ.get("QWEN_ASR_SOURCE", "").strip()),
                        draft_interval=draft_interval(), backend="qwen")


def serve():
    base.serve(path=socket_path(), service=make_service(), label="qwen-asr-service")


def transcribe_file(path):
    import wave
    with wave.open(path, "rb") as wav:
        if wav.getframerate() != SAMPLE_RATE or wav.getnchannels() != 1 or wav.getsampwidth() != 2:
            print("需要 16 kHz 单声道 16 位 WAV", file=sys.stderr)
            return 2
        pcm = wav.readframes(wav.getnframes())
    engine = QwenAsrEngine()
    engine.load()
    started = time.monotonic()
    text = engine.transcribe(pcm)
    print(f"[{len(pcm) / BYTES_PER_SECOND:.1f}s 音频，识别 {time.monotonic() - started:.2f}s]", file=sys.stderr)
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
            runtime.append(f"{name} 已安装")
        except ImportError:
            runtime.append(f"{name} 缺失")
    print(f"parec: {parec or 'missing'}\n模型: {engine.directory} ({'就绪' if not missing else '缺失 ' + ', '.join(missing)})\n"
          f"运行库: {'; '.join(runtime)}\n语言: {engine.language or 'auto'}")
    return 0 if (parec and not missing and not any("缺失" in item for item in runtime)) else 1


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
