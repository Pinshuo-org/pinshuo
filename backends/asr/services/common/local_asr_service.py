#!/usr/bin/env python3
"""本地语音识别服务：用本机 CPU 运行开源的 SenseVoice-Small（sherpa-onnx），对外提供 API v1 语音服务。

和豆包、讯飞服务并列：接口沿用豆包输入服务 API v1 的 `status`、`stats` 与 `speech.*` 子集，
socket 在 `$XDG_RUNTIME_DIR/local-asr-service/api.sock`。按下 `speech.press` 开始用 `parec` 录默认麦克风（16 kHz 单声道；`ASR_AUDIO_INPUT=1` 时改为由 Gateway 经适配后端推音频，用 `speech.audio` 送进来，不碰麦克风），
录音期间每隔约 1 秒对已录部分识别一次作为草稿，`speech.release` 后对整段识别并给出最终文本。不联网，不上传任何音频。

用法：
  local_asr_service.py serve                 常驻服务（加载模型后就绪）
  local_asr_service.py probe                 检查 parec、模型文件和 sherpa-onnx
  local_asr_service.py status                查询正在运行的服务
  local_asr_service.py listen [SECONDS]      通过正在运行的服务录麦克风若干秒并打印结果（默认 5 秒）
  local_asr_service.py transcribe FILE.wav   不经服务，直接识别一个 16 kHz 单声道 WAV 并打印结果
"""
import base64
import binascii
import json
import os
import shutil
import signal
import socket
import socketserver
import subprocess
import sys
import threading
import time
from pathlib import Path

API = 1
SAMPLE_RATE = 16000
BYTES_PER_SECOND = SAMPLE_RATE * 2  # s16le 单声道
MIN_AUDIO_S = 0.3        # 更短的录音按"没说话"处理（轻点按键）
MAX_AUDIO_S = 120.0      # 一次录音的上限，超过的部分丢弃
DRAFT_INTERVAL_S = 1.0   # 录音期间草稿识别的间隔
RESULT_WAIT_S = 15.0     # 松开后等待最终文本的上限
MAX_REQUEST_BYTES = 8192  # 一行请求的上限(speech.audio 带 base64 音频,单条约 4 KB)
MAX_AUDIO_PART = 4096    # 一条 speech.audio 带的原始音频上限(字节)


def socket_path():
    override = os.environ.get("LOCAL_ASR_SOCKET", "").strip()
    if override:
        return Path(override)
    return Path(os.environ["XDG_RUNTIME_DIR"]) / "local-asr-service" / "api.sock"


def model_dir():
    override = os.environ.get("LOCAL_ASR_MODEL_DIR", "").strip()
    if override:
        return Path(override)
    data = os.environ.get("XDG_DATA_HOME", "").strip() or str(Path.home() / ".local" / "share")
    return Path(data) / "local-asr-service" / "models" / "sense-voice"


def num_threads():
    try:
        return max(1, int(os.environ.get("LOCAL_ASR_THREADS", "4")))
    except ValueError:
        return 4


class SpeechError(Exception):
    def __init__(self, reason, detail=None):
        super().__init__(reason)
        self.reason = reason
        self.detail = detail


class SenseVoiceEngine:
    """sherpa-onnx 的 SenseVoice（int8）离线识别器。输入是 16 kHz 单声道 s16le 字节，输出文本。"""

    def __init__(self, directory=None, threads=None):
        self.directory = Path(directory) if directory else model_dir()
        self.threads = threads or num_threads()
        self.recognizer = None

    def load(self):
        model = self.directory / "model.int8.onnx"
        tokens = self.directory / "tokens.txt"
        for path in (model, tokens):
            if not path.is_file():
                raise SpeechError("model_missing", f"{path} not found; run local-asr-install.sh")
        try:
            import sherpa_onnx
        except ImportError as error:
            raise SpeechError("sherpa_missing", str(error)) from None
        self.recognizer = sherpa_onnx.OfflineRecognizer.from_sense_voice(
            model=str(model), tokens=str(tokens), num_threads=self.threads,
            use_itn=True, language="auto", provider="cpu")
        self.transcribe(b"\0\0" * SAMPLE_RATE)  # 预热一次，第一句不再慢

    def transcribe(self, pcm):
        import numpy as np
        samples = np.frombuffer(pcm, dtype="<i2").astype("float32") / 32768.0
        stream = self.recognizer.create_stream()
        stream.accept_waveform(SAMPLE_RATE, samples)
        self.recognizer.decode_stream(stream)
        return (stream.result.text or "").strip()


class ParecRecorder:
    """用 `parec` 从 PulseAudio/PipeWire 录 16 kHz 单声道 s16le，缓存在内存里。"""

    def __init__(self, source=None):
        self.source = source if source is not None else os.environ.get("LOCAL_ASR_SOURCE", "").strip()
        self.proc = None
        self.reader = None
        self.buffer = bytearray()
        self.lock = threading.Lock()

    def start(self):
        if not shutil.which("parec"):
            raise SpeechError("recorder_missing", "parec is not installed")
        cmd = ["parec", "--format=s16le", f"--rate={SAMPLE_RATE}", "--channels=1", "--latency-msec=50"]
        if self.source:
            cmd.append(f"--device={self.source}")
        self.buffer = bytearray()
        try:
            self.proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, bufsize=0)
        except OSError as error:
            raise SpeechError("recorder_failed", str(error)) from None
        self.reader = threading.Thread(target=self._read_loop, args=(self.proc,), name="local-asr-recorder", daemon=True)
        self.reader.start()

    def _read_loop(self, proc):
        limit = int(MAX_AUDIO_S * BYTES_PER_SECOND)
        try:
            while True:
                chunk = proc.stdout.read(4096)
                if not chunk:
                    break
                with self.lock:
                    if len(self.buffer) < limit:
                        self.buffer.extend(chunk)
        except (OSError, ValueError):
            pass

    def snapshot(self):
        with self.lock:
            return bytes(self.buffer) if len(self.buffer) % 2 == 0 else bytes(self.buffer[:-1])

    def stop(self):
        proc, self.proc = self.proc, None
        if proc is not None:
            proc.terminate()
            try:
                proc.wait(timeout=2)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        if self.reader is not None:
            self.reader.join(timeout=2)
            self.reader = None
        return self.snapshot()


def audio_push_enabled():
    """音频由 Gateway 推来(拼说决策 0045,适配后端以 --audio-input 启动,容器入口设 ASR_AUDIO_INPUT=1):不再用 parec 录麦克风。"""
    return os.environ.get("ASR_AUDIO_INPUT", "").strip() not in ("", "0")


class PushRecorder:
    """录音缓存,音频不是自己录的,而是经 `speech.audio` 推进来(适配后端按偏移整理好、按序送来)。接口与 ParecRecorder 一致。"""

    def __init__(self):
        self.buffer = bytearray()
        self.closed = False
        self.lock = threading.Lock()

    def start(self):
        self.buffer = bytearray()
        self.closed = False

    def feed(self, pcm):
        limit = int(MAX_AUDIO_S * BYTES_PER_SECOND)
        with self.lock:
            if self.closed:
                return
            room = limit - len(self.buffer)
            if room > 0:
                self.buffer.extend(pcm[:room])

    def snapshot(self):
        with self.lock:
            return bytes(self.buffer) if len(self.buffer) % 2 == 0 else bytes(self.buffer[:-1])

    def stop(self):
        with self.lock:
            self.closed = True
        return self.snapshot()


def default_recorder_factory(source_env):
    """默认的录音器工厂:推送模式下是 PushRecorder,否则是读 `$source_env` 指定设备的 parec。"""
    if audio_push_enabled():
        return PushRecorder
    return lambda: ParecRecorder(os.environ.get(source_env, "").strip())


def decode_audio(request):
    """`speech.audio` 的 params.data(base64)解成 s16le 字节。不合格就拒绝。"""
    params = request.get("params")
    data = params.get("data") if isinstance(params, dict) else None
    if not isinstance(data, str):
        raise SpeechError("invalid_request")
    try:
        pcm = base64.b64decode(data, validate=True)
    except (binascii.Error, ValueError):
        raise SpeechError("invalid_request") from None
    if len(pcm) % 2 or len(pcm) > MAX_AUDIO_PART:
        raise SpeechError("invalid_request")
    return pcm


class Session:
    """一次 speech.press .. speech.ack/cancel。"""

    def __init__(self, session_id, owner, recorder):
        self.id = session_id
        self.owner = owner
        self.recorder = recorder
        self.pressed_at = time.monotonic()
        self.released_at = None
        self.released = False
        self.draft = ""
        self.final_text = None
        self.no_speech = False
        self.failure = None
        self.audio_seconds = 0.0
        self.cancelled = False

    def is_finished(self):
        return self.final_text is not None or self.no_speech or self.failure is not None

    def poll(self):
        if self.failure:
            return {"kind": "failure", "reason": self.failure}
        if self.no_speech:
            return {"kind": "no_speech"}
        if self.final_text is not None:
            return {"kind": "final", "text": self.final_text}
        if self.released and self.released_at is not None and (time.monotonic() - self.released_at) >= RESULT_WAIT_S:
            self.failure = "timeout"
            return {"kind": "failure", "reason": "timeout"}
        if self.draft:
            return {"kind": "draft", "text": self.draft}
        return {"kind": "pending"}


class Service:
    def __init__(self, engine=None, recorder_factory=None, draft_interval=DRAFT_INTERVAL_S, backend="sensevoice"):
        self.engine = engine or SenseVoiceEngine()
        self.backend = backend                # status 里报告的后端名；qwen_asr_service 复用本类时改成 "qwen"
        self.recorder_factory = recorder_factory or default_recorder_factory("LOCAL_ASR_SOURCE")
        self.draft_interval = draft_interval
        self.state, self.detail = "starting", ""
        self.current = None
        self.issued = 0
        self.lock = threading.Lock()
        self.engine_lock = threading.Lock()  # 草稿和最终识别共用一个识别器，串行执行
        self.processed = self.transcribed = 0
        self.audio_seconds = 0.0

    def start(self, background=True):
        with self.lock:
            self.state, self.detail = "starting", ""
        if background:
            threading.Thread(target=self._load, name="local-asr-loader", daemon=True).start()
            return True
        return self._load()

    def _load(self):
        try:
            self.engine.load()
        except SpeechError as error:
            with self.lock:
                self.state = "failed"
                self.detail = f"{error.reason}: {error.detail}" if error.detail else error.reason
            return False
        except Exception as error:  # 模型文件损坏之类，不让加载线程静默死掉
            with self.lock:
                self.state, self.detail = "failed", f"load_failed: {error}"[:200]
            return False
        with self.lock:
            self.state, self.detail = "ready", ""
        return True

    def status(self):
        with self.lock:
            activity = "idle"
            if self.state == "ready" and self.current is not None:
                activity = "recognizing" if self.current.released else "recording"
            return {
                "api": API,
                "state": self.state,
                "activity": activity,
                "features": ["speech", "usage_stats"],
                "backend": self.backend,
                "detail": self.detail,
            }

    def stats(self):
        with self.lock:
            return {"processed": self.processed, "transcribed": self.transcribed, "seconds": round(self.audio_seconds, 1)}

    def _require_session(self, request, owner):
        current = self.current
        if current is None or request.get("session") != current.id or current.owner != owner:
            raise SpeechError("unknown_session")
        return current

    def _draft_loop(self, session):
        last = 0
        while True:
            time.sleep(self.draft_interval)
            with self.lock:
                if self.current is not session or session.released or session.cancelled:
                    return
            pcm = session.recorder.snapshot()
            if len(pcm) < MIN_AUDIO_S * BYTES_PER_SECOND or len(pcm) - last < 0.5 * BYTES_PER_SECOND:
                continue
            last = len(pcm)
            try:
                with self.engine_lock:
                    text = self.engine.transcribe(pcm)
            except Exception:
                continue
            with self.lock:
                if self.current is session and not session.released and not session.cancelled and text:
                    session.draft = text

    def _finish(self, session):
        """松开之后：停止录音，识别整段，写入最终结果。在自己的线程里运行，不占服务锁。"""
        pcm = session.recorder.stop()
        seconds = len(pcm) / BYTES_PER_SECOND
        text, failure = "", None
        if not pcm:
            failure = "no_audio"
        elif seconds >= MIN_AUDIO_S:
            try:
                with self.engine_lock:
                    text = self.engine.transcribe(pcm)
            except Exception as error:
                failure = f"decode_failed: {error}"[:120]
        with self.lock:
            if session.cancelled:
                return
            session.audio_seconds = seconds
            if failure:
                session.failure = failure
            elif text:
                session.final_text = text
            else:
                session.no_speech = True

    def handle(self, request, owner):
        method = request.get("method")
        if method == "status":
            return self.status()
        if method == "stats":
            return self.stats()
        with self.lock:
            if method == "speech.press":
                if self.state != "ready":
                    raise SpeechError("engine_unavailable", self.detail)
                if self.current is not None:
                    raise SpeechError("speech_busy")
                recorder = self.recorder_factory()
                recorder.start()  # 起不来就抛 SpeechError，不建会话
                self.issued += 1
                session = Session(self.issued, owner, recorder)
                self.current = session
                if self.draft_interval > 0:  # 间隔为 0 表示不做草稿（识别一次很慢的引擎）
                    threading.Thread(target=self._draft_loop, args=(session,), name="local-asr-draft", daemon=True).start()
                return {"session": session.id}
            if method == "speech.audio":
                # Gateway 推来的音频(决策 0045)。由适配后端另开的连接送来,所以只认会话号,不认连接;松开之后不再收。
                current = self.current
                if current is None or request.get("session") != current.id or current.released or current.cancelled:
                    raise SpeechError("unknown_session")
                feed = getattr(current.recorder, "feed", None)
                if feed is None:
                    raise SpeechError("audio_not_supported")
                feed(decode_audio(request))
                return {}
            if method in ("speech.release", "speech.poll", "speech.ack", "speech.cancel"):
                current = self._require_session(request, owner)
                if method == "speech.release":
                    if current.failure:
                        reason = current.failure
                        self._settle(current, count=False)
                        raise SpeechError("recognition_failed", reason)
                    if not current.released:
                        current.released = True
                        current.released_at = time.monotonic()
                        threading.Thread(target=self._finish, args=(current,), name="local-asr-finish", daemon=True).start()
                    return {}
                if method == "speech.poll":
                    result = current.poll()
                    if result["kind"] == "no_speech":
                        self._settle(current)
                        return result
                    if result["kind"] == "failure":
                        self._settle(current, count=False)
                        raise SpeechError("recognition_failed", result["reason"])
                    return result
                if method == "speech.ack":
                    if not current.is_finished():
                        raise SpeechError("final_not_ready")
                    self._settle(current)
                    return {}
                self._abort(current)
                return {}
        raise SpeechError("unknown_method")

    def _settle(self, current, count=True):
        if count:
            self.processed += 1
            if current.final_text:
                self.transcribed += 1
                self.audio_seconds += current.audio_seconds
        if self.current is current:
            self.current = None

    def _abort(self, current):
        """取消或拥有者断线：停止录音，丢弃结果。已持有 self.lock。"""
        current.cancelled = True
        threading.Thread(target=current.recorder.stop, name="local-asr-stop", daemon=True).start()
        self._settle(current, count=False)

    def drop_owner(self, owner):
        with self.lock:
            if self.current is not None and self.current.owner == owner:
                self._abort(self.current)

    def stop(self):
        with self.lock:
            current, self.current = self.current, None
            if current is not None:
                current.cancelled = True
        if current is not None:
            current.recorder.stop()


def json_line(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf-8") + b"\n"


def make_handler(service):
    class Handler(socketserver.StreamRequestHandler):
        def handle(self):
            owner = id(self)
            try:
                for raw in self.rfile:
                    if len(raw) >= MAX_REQUEST_BYTES:
                        self.wfile.write(json_line({"ok": False, "error": "invalid_request"}))
                        continue
                    try:
                        request = json.loads(raw)
                        if not isinstance(request, dict):
                            raise ValueError
                    except ValueError:
                        self.wfile.write(json_line({"ok": False, "error": "invalid_request"}))
                        continue
                    try:
                        reply = {"ok": True, "result": service.handle(request, owner)}
                    except SpeechError as error:
                        reply = {"ok": False, "error": error.reason}
                        if error.detail:
                            reply["detail"] = error.detail
                    self.wfile.write(json_line(reply))
            except (ConnectionError, BrokenPipeError):
                pass
            finally:
                service.drop_owner(owner)

    return Handler


class Server(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    daemon_threads = True


def serve(path=None, service=None, label="local-asr-service"):
    """常驻服务。`path`、`service`、`label` 让同协议的兄弟服务（qwen_asr_service）复用这段代码。"""
    path = Path(path) if path else socket_path()
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    if path.exists():
        path.unlink()
    service = service or Service()
    service.start()
    print(f"{label}: starting", flush=True)
    os.umask(0o077)
    server = Server(str(path), make_handler(service))

    def shutdown(*_args):
        threading.Thread(target=server.shutdown, daemon=True).start()

    signal.signal(signal.SIGTERM, shutdown)
    signal.signal(signal.SIGINT, shutdown)
    try:
        server.serve_forever()
    finally:
        service.stop()
        server.server_close()
        path.unlink(missing_ok=True)


def client_call(method, socket_file=None, **params):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(10)
        client.connect(str(socket_file or socket_path()))
        client.sendall(json_line({"method": method, **params}))
        reply = json.loads(client.makefile("rb").readline())
    if not reply["ok"]:
        raise SpeechError(reply["error"], reply.get("detail"))
    return reply["result"]


def listen_once(seconds=5.0, socket_file=None):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(20)
        client.connect(str(socket_file or socket_path()))
        reader = client.makefile("rb")

        def rpc(method, **params):
            client.sendall(json_line({"method": method, **params}))
            reply = json.loads(reader.readline())
            if not reply["ok"]:
                raise SpeechError(reply["error"], reply.get("detail"))
            return reply["result"]

        sid = rpc("speech.press")["session"]
        time.sleep(seconds)
        rpc("speech.release", session=sid)
        deadline = time.monotonic() + RESULT_WAIT_S + 1
        while time.monotonic() < deadline:
            res = rpc("speech.poll", session=sid)
            if res["kind"] in ("final", "no_speech"):
                rpc("speech.ack", session=sid)
                if res["kind"] == "final":
                    print(res["text"])
                    return 0
                print("no_speech", file=sys.stderr)
                return 1
            time.sleep(0.1)
    print("timeout", file=sys.stderr)
    return 1


def transcribe_file(path):
    import wave
    with wave.open(path, "rb") as wav:
        if wav.getframerate() != SAMPLE_RATE or wav.getnchannels() != 1 or wav.getsampwidth() != 2:
            print("需要 16 kHz 单声道 16 位 WAV", file=sys.stderr)
            return 2
        pcm = wav.readframes(wav.getnframes())
    engine = SenseVoiceEngine()
    engine.load()
    started = time.monotonic()
    text = engine.transcribe(pcm)
    print(f"{text}\n[{len(pcm) / BYTES_PER_SECOND:.1f}s 音频，识别 {time.monotonic() - started:.2f}s]", file=sys.stderr)
    print(text)
    return 0


def probe():
    parec = "不需要(音频由 Gateway 推来)" if audio_push_enabled() else shutil.which("parec")
    directory = model_dir()
    files_ok = all((directory / name).is_file() for name in ("model.int8.onnx", "tokens.txt"))
    try:
        import sherpa_onnx
        sherpa = f"已安装 {sherpa_onnx.__version__}"
    except ImportError:
        sherpa = "缺失"
    print(f"parec: {parec or 'missing'}\n模型: {directory} ({'就绪' if files_ok else '缺失'})\nsherpa-onnx: {sherpa}")
    return 0 if (parec and files_ok and sherpa != "缺失") else 1


def main(argv):
    command = argv[1] if len(argv) > 1 else "serve"
    if command == "serve":
        serve()
        return 0
    if command == "probe":
        return probe()
    if command == "status":
        try:
            print(json.dumps(client_call("status"), ensure_ascii=False))
            return 0
        except (OSError, SpeechError) as error:
            print(json.dumps({"state": "stopped", "error": str(error)}, ensure_ascii=False))
            return 1
    if command == "listen":
        return listen_once(float(argv[2]) if len(argv) > 2 else 5.0)
    if command == "transcribe" and len(argv) > 2:
        return transcribe_file(argv[2])
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
