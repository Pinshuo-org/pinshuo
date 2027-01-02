#!/usr/bin/env python3
"""Local speech recognition service: runs the open-source SenseVoice-Small (sherpa-onnx) on local CPU and serves the API v1 speech service.

Alongside the Doubao and iFlytek services: the interface follows the `status`, `stats` and `speech.*` subset of the Doubao input service API v1,
the socket is at `$XDG_RUNTIME_DIR/local-asr-service/api.sock`. `speech.press` starts recording the default microphone with `parec` (16 kHz mono; with `ASR_AUDIO_INPUT=1` the Gateway instead pushes audio through the adapter backend, sent with `speech.audio`, and the microphone is not touched),
and while recording, a draft is recognized about once per second on the part recorded so far; after `speech.release` the whole recording is recognized and the final text is given. No network; no audio is uploaded.

Usage:
  local_asr_service.py serve                 resident service (ready once the model is loaded)
  local_asr_service.py probe                 check parec, model files and sherpa-onnx
  local_asr_service.py status                query the running service
  local_asr_service.py listen [SECONDS]      record the microphone for a few seconds through the running service and print the result (default 5 seconds)
  local_asr_service.py transcribe FILE.wav   recognize one 16 kHz mono WAV directly, without the service, and print the result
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
BYTES_PER_SECOND = SAMPLE_RATE * 2  # s16le mono
MIN_AUDIO_S = 0.3        # shorter recordings are treated as no speech (a light tap)
MAX_AUDIO_S = 120.0      # maximum length of one recording; anything beyond it is dropped
DRAFT_INTERVAL_S = 1.0   # interval of draft recognition while recording
RESULT_WAIT_S = 15.0     # maximum wait for the final text after release
MAX_REQUEST_BYTES = 8192  # maximum size of one request line (speech.audio carries base64 audio, about 4 KB each)
MAX_AUDIO_PART = 4096    # raw audio limit carried by one speech.audio (bytes)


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


# SenseVoice given a long recording in one piece drops most of it (a 60 s sentence came back as its first few clauses), so it is
# split at silences too; CHUNK_S + SEARCH_S must not exceed LONG_AUDIO_S.
LONG_AUDIO_S = 20.0  # longer recordings are split at silences and recognized piece by piece
CHUNK_S = 15.0
SEARCH_S = 5.0       # look in the window before each target length for the quietest stretch to cut at
FRAME = 320          # 20 ms at 16 kHz


def split_points(samples, target_s=CHUNK_S, search_s=SEARCH_S):
    """Split a long recording into pieces no longer than target_s: each piece is cut at the lowest-energy 20 ms point within the last search_s of it. Returns the cut points (sample indices)."""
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


def join_pieces(texts):
    """Join the pieces' texts. A space goes only between two ASCII characters, so Chinese does not get one at each cut."""
    joined = ""
    for text in filter(None, texts):
        if joined and joined[-1].isascii() and text[0].isascii():
            joined += " "
        joined += text
    return joined


class SenseVoiceEngine:
    """Offline SenseVoice (int8) recognizer for sherpa-onnx. Input is 16 kHz mono s16le bytes; output is text."""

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
        self.transcribe(b"\0\0" * SAMPLE_RATE)  # warm up once so the first sentence is not slow

    def transcribe(self, pcm):
        import numpy as np
        samples = np.frombuffer(pcm, dtype="<i2").astype("float32") / 32768.0
        if len(samples) <= LONG_AUDIO_S * SAMPLE_RATE:
            return self._chunk(samples)
        edges = [0] + split_points(samples) + [len(samples)]
        return join_pieces(self._chunk(samples[a:b]) for a, b in zip(edges, edges[1:]))

    def _chunk(self, samples):
        stream = self.recognizer.create_stream()
        stream.accept_waveform(SAMPLE_RATE, samples)
        self.recognizer.decode_stream(stream)
        return (stream.result.text or "").strip()


class ParecRecorder:
    """Records 16 kHz mono s16le from PulseAudio/PipeWire with `parec`, buffered in memory."""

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
    """Audio is pushed by the Gateway (Pinshuo decision 0045; the adapter backend starts with --audio-input and the container entrypoint sets ASR_AUDIO_INPUT=1): parec no longer records the microphone."""
    return os.environ.get("ASR_AUDIO_INPUT", "").strip() not in ("", "0")


class PushRecorder:
    """Recording buffer. The audio is not recorded here; it is pushed in through `speech.audio` (the adapter backend orders it by offset and sends it in sequence). Interface matches ParecRecorder."""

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
    """Default recorder factory: PushRecorder in push mode, otherwise parec reading the device given by `$source_env`."""
    if audio_push_enabled():
        return PushRecorder
    return lambda: ParecRecorder(os.environ.get(source_env, "").strip())


def decode_audio(request):
    """Decode `speech.audio`'s params.data (base64) into s16le bytes. Malformed input is rejected."""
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
    """One speech.press .. speech.ack/cancel exchange."""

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
        self.backend = backend                # backend name reported in status; qwen_asr_service changes it to "qwen" when it reuses this class
        self.recorder_factory = recorder_factory or default_recorder_factory("LOCAL_ASR_SOURCE")
        self.draft_interval = draft_interval
        self.state, self.detail = "starting", ""
        self.current = None
        self.issued = 0
        self.lock = threading.Lock()
        self.engine_lock = threading.Lock()  # draft and final recognition share one recognizer and run in series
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
        except Exception as error:  # e.g. corrupt model files; do not let the load thread die silently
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
        """After release: stop recording, recognize the whole recording and write the final result. Runs in its own thread and does not hold the service lock."""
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
                recorder.start()  # if it cannot start, raise SpeechError and do not create the session
                self.issued += 1
                session = Session(self.issued, owner, recorder)
                self.current = session
                if self.draft_interval > 0:  # interval 0 means no drafts (for engines where one recognition is very slow)
                    threading.Thread(target=self._draft_loop, args=(session,), name="local-asr-draft", daemon=True).start()
                return {"session": session.id}
            if method == "speech.audio":
                # Audio pushed by the Gateway (decision 0045). It arrives on a connection the adapter backend opens separately, so only the session id is checked, not the connection; nothing is accepted after release.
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
        """Cancel, or owner disconnected: stop recording and discard the result. The caller already holds self.lock."""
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
    # a service that takes a vocabulary sets a larger limit of its own
    limit = getattr(service, "max_request_bytes", MAX_REQUEST_BYTES)

    class Handler(socketserver.StreamRequestHandler):
        def handle(self):
            owner = id(self)
            try:
                for raw in self.rfile:
                    if len(raw) >= limit:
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
    """Resident service. `path`, `service` and `label` let sibling services with the same protocol (qwen_asr_service) reuse this code."""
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
            print("needs a 16 kHz mono 16-bit WAV", file=sys.stderr)
            return 2
        pcm = wav.readframes(wav.getnframes())
    engine = SenseVoiceEngine()
    engine.load()
    started = time.monotonic()
    text = engine.transcribe(pcm)
    print(f"{text}\n[{len(pcm) / BYTES_PER_SECOND:.1f}s audio, recognized in {time.monotonic() - started:.2f}s]", file=sys.stderr)
    print(text)
    return 0


def probe():
    parec = "not needed (audio is pushed by the Gateway)" if audio_push_enabled() else shutil.which("parec")
    directory = model_dir()
    files_ok = all((directory / name).is_file() for name in ("model.int8.onnx", "tokens.txt"))
    try:
        import sherpa_onnx
        sherpa = f"installed {sherpa_onnx.__version__}"
    except ImportError:
        sherpa = "missing"
    print(f"parec: {parec or 'missing'}\nmodel: {directory} ({'ready' if files_ok else 'missing'})\nsherpa-onnx: {sherpa}")
    return 0 if (parec and files_ok and sherpa != "missing") else 1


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
