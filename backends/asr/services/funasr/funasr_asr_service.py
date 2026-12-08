#!/usr/bin/env python3
"""Fun-ASR-Nano 本地语音识别服务：用本机 CPU 运行阿里 Fun-ASR-Nano-2512（sherpa-onnx 的 int8 版本），对外提供 API v1 语音服务。

和豆包、讯飞、本地 SenseVoice、Azure、Qwen3 服务并列的第六路：接口和会话逻辑与 `local_asr_service.py` 完全相同（本文件复用它的 `Service`、
录音和 socket 处理，只换识别引擎），socket 在 `$XDG_RUNTIME_DIR/funasr-asr-service/api.sock`（`FUNASR_ASR_SOCKET` 可覆盖）。
它是另一个进程、另一个模型，可以和其他几路同时常驻、同时参与多路对比。不联网，不上传任何音频。

用法：
  funasr_asr_service.py serve                 常驻服务（加载模型后就绪）
  funasr_asr_service.py probe                 检查 parec、模型文件和 sherpa-onnx
  funasr_asr_service.py status                查询正在运行的服务
  funasr_asr_service.py listen [SECONDS]      通过正在运行的服务录麦克风若干秒并打印结果（默认 5 秒）
  funasr_asr_service.py transcribe FILE.wav   不经服务，直接识别一个 16 kHz 单声道 WAV 并打印结果

环境变量：FUNASR_ASR_MODEL_DIR（模型目录）、FUNASR_ASR_THREADS（默认 4）、FUNASR_ASR_LANGUAGE（默认空，自动检测）、
FUNASR_ASR_DRAFT_INTERVAL（草稿识别间隔秒数，默认 0 即不做草稿）、FUNASR_ASR_SOCKET、FUNASR_ASR_SOURCE（麦克风设备）。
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

LONG_AUDIO_S = 30.0  # 更长的录音在静音处切开再逐段识别
CHUNK_S = 25.0
SEARCH_S = 5.0       # 在每段目标长度之前的这段时间里找最安静的一小段作切点
FRAME = SAMPLE_RATE // 50  # 20 ms
MODEL_FILES = ("encoder_adaptor.int8.onnx", "llm.int8.onnx", "embedding.int8.onnx",
               "Qwen3-0.6B/tokenizer.json", "Qwen3-0.6B/vocab.json", "Qwen3-0.6B/merges.txt")


def socket_path():
    override = os.environ.get("FUNASR_ASR_SOCKET", "").strip()
    if override:
        return Path(override)
    return Path(os.environ["XDG_RUNTIME_DIR"]) / "funasr-asr-service" / "api.sock"


def model_dir():
    override = os.environ.get("FUNASR_ASR_MODEL_DIR", "").strip()
    if override:
        return Path(override)
    data = os.environ.get("XDG_DATA_HOME", "").strip() or str(Path.home() / ".local" / "share")
    return Path(data) / "funasr-asr-service" / "models" / "funasr-nano-int8"


def num_threads():
    try:
        return max(1, int(os.environ.get("FUNASR_ASR_THREADS", "4")))
    except ValueError:
        return 4


def language():
    """传给模型的语言，空字符串为自动检测（实测对中英混说够用）。"""
    return os.environ.get("FUNASR_ASR_LANGUAGE", "").strip()


def draft_interval():
    try:
        return max(0.0, float(os.environ.get("FUNASR_ASR_DRAFT_INTERVAL", "0")))
    except ValueError:
        return 0.0


def split_points(samples, target_s=CHUNK_S, search_s=SEARCH_S):
    """把长录音切成不超过 target_s 的若干段：每一段在末尾 search_s 内找能量最低的 20 ms 处切开。返回切点（采样序号）。"""
    import numpy as np
    points = []
    start = 0
    target = int(target_s * SAMPLE_RATE)
    window = int(search_s * SAMPLE_RATE)
    while len(samples) - start > target + window:
        lo = start + target - window
        count = window // FRAME
        frames = np.abs(samples[lo:lo + count * FRAME]).reshape(count, FRAME)
        cut = lo + int(frames.mean(axis=1).argmin()) * FRAME + FRAME // 2
        points.append(cut)
        start = cut
    return points


_FROM_ENV = object()  # lang 参数的缺省值：读 FUNASR_ASR_LANGUAGE；显式传字符串才覆盖


class FunAsrEngine:
    """Fun-ASR-Nano 的 sherpa-onnx 流水线。输入 16 kHz 单声道 s16le 字节，输出文本。"""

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
        self.transcribe(b"\0\0" * SAMPLE_RATE)  # 预热一次，第一句不再慢

    def _chunk(self, samples):
        stream = self.recognizer.create_stream()
        stream.accept_waveform(SAMPLE_RATE, samples)
        self.recognizer.decode_stream(stream)
        return (stream.result.text or "").strip()

    def transcribe(self, pcm):
        import numpy as np
        samples = np.frombuffer(pcm, dtype="<i2").astype("float32") / 32768.0
        if len(samples) <= LONG_AUDIO_S * SAMPLE_RATE:
            return self._chunk(samples)
        edges = [0] + split_points(samples) + [len(samples)]
        texts = [self._chunk(samples[edges[i]:edges[i + 1]]) for i in range(len(edges) - 1)]
        return " ".join(text for text in texts if text)


def make_service():
    return base.Service(engine=FunAsrEngine(), recorder_factory=lambda: base.ParecRecorder(os.environ.get("FUNASR_ASR_SOURCE", "").strip()),
                        draft_interval=draft_interval(), backend="funasr")


def serve():
    base.serve(path=socket_path(), service=make_service(), label="funasr-asr-service")


def transcribe_file(path):
    import wave
    with wave.open(path, "rb") as wav:
        if wav.getframerate() != SAMPLE_RATE or wav.getnchannels() != 1 or wav.getsampwidth() != 2:
            print("需要 16 kHz 单声道 16 位 WAV", file=sys.stderr)
            return 2
        pcm = wav.readframes(wav.getnframes())
    engine = FunAsrEngine()
    engine.load()
    started = time.monotonic()
    text = engine.transcribe(pcm)
    print(f"[{len(pcm) / BYTES_PER_SECOND:.1f}s 音频，识别 {time.monotonic() - started:.2f}s]", file=sys.stderr)
    print(text)
    return 0


def probe():
    import shutil
    parec = shutil.which("parec")
    engine = FunAsrEngine()
    missing = engine.missing_files()
    try:
        import sherpa_onnx
        runtime = f"sherpa-onnx {sherpa_onnx.__version__}" + ("" if hasattr(sherpa_onnx.OfflineRecognizer, "from_funasr_nano") else "（太旧，不支持 Fun-ASR-Nano）")
    except ImportError:
        runtime = "sherpa-onnx 缺失"
    print(f"parec: {parec or 'missing'}\n模型: {engine.directory} ({'就绪' if not missing else '缺失 ' + ', '.join(missing)})\n"
          f"运行库: {runtime}\n语言: {engine.language or 'auto'}")
    return 0 if (parec and not missing and "缺失" not in runtime and "太旧" not in runtime) else 1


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
