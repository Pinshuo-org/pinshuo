#!/usr/bin/env python3
"""Azure live-transcription voice service (decision 0077): a `gpt-live-transcribe` deployment on a Microsoft Foundry resource, reached over the realtime WebSocket, serving the API v1 speech service.

The session protocol, the audio recorders and the vocabulary reading are those of the Azure Speech service (`azure_service.py`); only the recognition differs.
Audio is uploaded to Azure. Configuration lives in `~/.config/azure-live-transcribe/credentials.env` and is not written into the repository.

One WebSocket is kept and reused across utterances (the deployment has a low request quota, and a new connection costs a handshake). If it breaks during an utterance,
a new one is opened and the whole utterance is sent again, once. A rate limit is reported as `rate_limited` and not retried.

Usage:
  azurelive_service.py serve                 resident service
  azurelive_service.py probe                 check the configuration and open one session
  azurelive_service.py status                query the running service
  azurelive_service.py transcribe FILE.wav   push one 16 kHz mono WAV at real-time speed and print the result

Environment variables: AZURE_OPENAI_ENDPOINT, AZURE_OPENAI_API_KEY, AZURE_OPENAI_DEPLOYMENT (required; may come from credentials.env);
AZURE_LIVE_LANGUAGES (language hints, default `zh,en`); AZURE_LIVE_KEYWORD_LIMIT (maximum vocabulary words sent as keywords, default 1000);
AZURE_SPEECH_PHRASES (`off` sends no keywords); AZURELIVE_SOCKET.
"""
import array
import base64
import json
import math
import os
import queue
import signal
import sys
import threading
import time
from operator import mul
from pathlib import Path

HERE = os.path.dirname(os.path.abspath(__file__))
# In the image azure_service.py is next to this file; in the repository it is in ../azure (python -I adds neither).
sys.path[:0] = [HERE, os.path.join(HERE, os.pardir, "azure")]

import azure_service as base  # noqa: E402
from azure_service import SAMPLE_RATE, SpeechError  # noqa: E402

MODEL_RATE = 24000
DEFAULT_LANGUAGES = "zh,en"
KEYWORD_LIMIT = 1000
MAX_CONNECTION_S = 50 * 60  # the service ends a realtime session after 60 minutes
CONNECT_TIMEOUT_S = 10.0
CLEAR_TIMEOUT_S = 3.0
APPEND_BYTES = MODEL_RATE // 10 * 2  # 100 ms, the chunk size used when an utterance is sent again


def credentials_path():
    root = os.environ.get("XDG_CONFIG_HOME", "").strip() or str(Path.home() / ".config")
    return Path(root) / "azure-live-transcribe" / "credentials.env"


def load_config():
    """Returns {endpoint, key, deployment}. Environment variables take precedence, then credentials.env. Raises SpeechError if anything is missing."""
    values = {}
    path = credentials_path()
    if path.is_file():
        for line in path.read_text(encoding="utf-8").splitlines():
            line = line.strip()
            if line and not line.startswith("#") and "=" in line:
                name, value = line.split("=", 1)
                values[name.strip()] = value.strip().strip("'\"")
    names = {"endpoint": "AZURE_OPENAI_ENDPOINT", "key": "AZURE_OPENAI_API_KEY", "deployment": "AZURE_OPENAI_DEPLOYMENT"}
    config = {field: os.environ.get(name, "").strip() or values.get(name, "") for field, name in names.items()}
    missing = [names[field] for field, value in config.items() if not value]
    if missing:
        raise SpeechError("credentials_missing", f"set {', '.join(missing)} in {path}")
    if not config["endpoint"].startswith("https://"):
        raise SpeechError("credentials_missing", "AZURE_OPENAI_ENDPOINT must start with https://")
    return config


def languages():
    raw = os.environ.get("AZURE_LIVE_LANGUAGES", "").strip() or DEFAULT_LANGUAGES
    return [part.strip() for part in raw.split(",") if part.strip()]


def keyword_limit():
    try:
        return max(0, int(os.environ.get("AZURE_LIVE_KEYWORD_LIMIT", "").strip() or KEYWORD_LIMIT))
    except ValueError:
        return KEYWORD_LIMIT


def usable_keywords(words):
    """The service rejects the whole session update if a keyword holds `<`, `>` or a line break, so such words are left out."""
    return [word for word in words if not any(ch in word for ch in "<>\r\n")][:keyword_limit()]


def session_update(deployment, language_list, keywords):
    transcription = {"model": deployment, "languages": language_list}
    if keywords:
        transcription["keywords"] = keywords
    return {"type": "session.update", "session": {"type": "transcription", "audio": {"input": {
        "format": {"type": "audio/pcm", "rate": MODEL_RATE}, "transcription": transcription, "turn_detection": None}}}}


def _taps(shift):
    """Hann-windowed sinc for the sample `shift` of an input sample after the eighth of the TAPS samples it reads."""
    centre = TAPS // 2 - 1 + shift
    taps = []
    for k in range(TAPS):
        x = math.pi * (k - centre)
        taps.append(math.sin(x) / x * (0.5 + 0.5 * math.cos(x / (TAPS // 2))))
    total = sum(taps)
    return [tap / total for tap in taps]


TAPS = 16


class Upsampler:
    """16 kHz to 24 kHz s16le by band-limited interpolation, fed piece by piece. (Linear interpolation lost English words in a comparison, decision 0077.)"""

    FILTERS = (None, _taps(1 / 3), _taps(2 / 3))  # by the position in thirds; on an input sample it is copied

    def __init__(self):
        self.samples = array.array("h", bytes(2 * (TAPS // 2 - 1)))  # silence before the first sample
        self.phase = 0  # position of the next output sample, in thirds of an input sample

    def feed(self, pcm):
        self.samples.frombytes(pcm)
        out = array.array("h")
        samples, phase = self.samples, self.phase
        while phase // 3 + TAPS <= len(samples):
            index, part = divmod(phase, 3)
            if part:
                value = round(sum(map(mul, samples[index:index + TAPS], self.FILTERS[part])))
                out.append(max(-32768, min(32767, value)))
            else:
                out.append(samples[index + TAPS // 2 - 1])
            phase += 2
        used = min(phase // 3, len(samples))
        del samples[:used]
        self.phase = phase - used * 3
        return out.tobytes()


class Refused(Exception):
    """The service answered and said no: trying again on a new connection would not help."""


def refusal_reason(code):
    if "rate_limit" in code or code == "429":
        return "rate_limited"
    if code in ("401", "403", "invalid_api_key"):
        return "credentials_rejected"
    return f"azure_error: {code}"[:200]


def open_socket(config, **options):
    from websockets.sync.client import connect
    url = config["endpoint"].rstrip("/").replace("https://", "wss://", 1) + "/openai/v1/realtime?intent=transcription"
    try:
        return connect(url, additional_headers={"api-key": config["key"]}, open_timeout=CONNECT_TIMEOUT_S, close_timeout=1, max_size=None, **options)
    except Exception as error:
        status = getattr(getattr(error, "response", None), "status_code", None)
        if status in (401, 403, 404, 429):
            raise Refused(refusal_reason(str(status))) from None
        raise


class Connection:
    def __init__(self, socket_):
        self.socket = socket_
        self.opened = time.monotonic()
        self.config = None  # the session.update last sent on it

    def send(self, event):
        self.socket.send(json.dumps(event, ensure_ascii=False))

    def append(self, pcm):
        self.send({"type": "input_audio_buffer.append", "audio": base64.b64encode(pcm).decode()})

    def receive(self, timeout=0):
        """The next event, or None if none arrived in time. Raises when the connection is gone."""
        try:
            return json.loads(self.socket.recv(timeout=timeout))
        except TimeoutError:
            return None

    def close(self):
        try:
            self.socket.close()
        except Exception:
            pass


class Pool:
    """Keeps at most one idle connection."""

    def __init__(self, open_connection):
        self.open_connection = open_connection
        self.lock = threading.Lock()
        self.idle = None
        self.closed = False

    def take(self):
        with self.lock:
            connection, self.idle = self.idle, None
        if connection is not None:
            try:
                while connection.receive() is not None:  # drop what arrived while idle; this also notices a closed connection
                    pass
                if time.monotonic() - connection.opened < MAX_CONNECTION_S:
                    return connection
            except Exception:
                pass
            connection.close()
        return Connection(self.open_connection())

    def give_back(self, connection):
        with self.lock:
            if not self.closed and self.idle is None:
                self.idle = connection
                return
        connection.close()

    def warm(self):
        """Open a connection ahead of the first key press; a failure shows up at that press instead."""
        try:
            self.give_back(Connection(self.open_connection()))
        except Exception as error:
            print(f"azurelive: could not connect yet ({type(error).__name__})", flush=True)

    def close(self):
        with self.lock:
            self.closed = True
            connection, self.idle = self.idle, None
        if connection is not None:
            connection.close()


class LiveRecognition:
    """One utterance, same interface as `azure_service.AzureRecognition`: `start`, `write` 16 kHz PCM, then `finish` or `cancel`.

    All socket work happens on one thread of its own, so a key press never waits for the network.
    """

    def __init__(self, pool, update, on_draft=None):
        self.pool = pool
        self.update = update
        self.on_draft = on_draft
        self.inbox = queue.Queue()
        self.upsampler = Upsampler()
        self.input_lock = threading.Lock()
        self.audio = bytearray()  # everything sent so far, kept to send again on a new connection
        self.commit_wanted = False
        self.cancel_wanted = False
        self.text = ""
        self.error = None
        self.done = threading.Event()
        self.abandoned = threading.Event()

    def start(self):
        threading.Thread(target=self._run, name="azurelive", daemon=True).start()

    def write(self, pcm):
        with self.input_lock:
            out = self.upsampler.feed(pcm)
            if out:
                self.inbox.put(("audio", out))

    def finish(self, timeout=base.RESULT_WAIT_S):
        self.inbox.put(("commit", None))
        if not self.done.wait(timeout):
            self.abandoned.set()
            return "", "timeout"
        return self.text, self.error

    def cancel(self):
        self.inbox.put(("cancel", None))

    def _run(self):
        try:
            for attempt in (1, 2):
                connection = None
                try:
                    connection = self.pool.take()
                    self._converse(connection)
                    return
                except Refused as refused:
                    self.error = str(refused)
                except Exception as error:
                    if attempt == 1 and not self.abandoned.is_set():
                        if connection is not None:
                            connection.close()
                        continue
                    self.error = f"connection_failed: {type(error).__name__}"
                if connection is not None:
                    connection.close()
                return
        finally:
            self.done.set()

    def _converse(self, connection):
        if connection.config != self.update:
            connection.send(self.update)
            connection.config = self.update
        for offset in range(0, len(self.audio), APPEND_BYTES):
            connection.append(bytes(self.audio[offset:offset + APPEND_BYTES]))
        if self.commit_wanted:
            connection.send({"type": "input_audio_buffer.commit"})
        partial = ""
        while not self.abandoned.is_set():
            try:
                kind, pcm = self.inbox.get(timeout=0.02)
                while True:
                    if kind == "audio":
                        self.audio.extend(pcm)
                        connection.append(pcm)
                    elif kind == "commit" and not self.commit_wanted:
                        self.commit_wanted = True
                        connection.send({"type": "input_audio_buffer.commit"})
                    elif kind == "cancel":
                        self.cancel_wanted = True
                        return self._clear(connection)
                    kind, pcm = self.inbox.get_nowait()
            except queue.Empty:
                pass
            while (event := connection.receive()) is not None:
                name = event.get("type", "")
                if name == "conversation.item.input_audio_transcription.delta":
                    partial += event.get("delta", "")
                    text = base.tidy_punctuation(partial.strip())
                    if text and self.on_draft is not None and not self.commit_wanted:
                        self.on_draft(text)
                elif name == "conversation.item.input_audio_transcription.completed" and self.commit_wanted:
                    self.text = base.tidy_punctuation(event.get("transcript", "").strip())
                    return self.pool.give_back(connection)
                elif name in ("error", "conversation.item.input_audio_transcription.failed"):
                    detail = event.get("error") or {}
                    code = str(detail.get("code") or detail.get("type") or "unknown")
                    if code == "session_expired":
                        raise ConnectionError(code)
                    raise Refused(refusal_reason(code))
        connection.close()

    def _clear(self, connection):
        """A cancelled utterance: empty the input buffer and keep the connection, unless that fails."""
        try:
            connection.send({"type": "input_audio_buffer.clear"})
            deadline = time.monotonic() + CLEAR_TIMEOUT_S
            while time.monotonic() < deadline:
                event = connection.receive(timeout=0.1)
                if event is not None and event.get("type") == "input_audio_buffer.cleared":
                    return self.pool.give_back(connection)
        except Exception:
            pass
        connection.close()


class Service(base.Service):
    def __init__(self, recognition_factory=None, recorder_factory=None, config=None, open_connection=None):
        super().__init__(recognition_factory, recorder_factory)
        self.load_config = config or load_config
        self.open_connection = open_connection
        self.pool = self.config = None

    def _keywords(self):
        if not base.phrases_enabled():
            return []
        try:
            pushed = self.pushed_phrases
            return usable_keywords(pushed if pushed is not None else self.phrase_source.phrases(keyword_limit()))
        except Exception:  # a vocabulary problem must not block dictation
            return []

    def set_vocabulary(self, params):
        super().set_vocabulary(params)
        return {"accepted": len(self._keywords())}

    def _default_recognition(self, on_draft):
        return LiveRecognition(self.pool, session_update(self.config["deployment"], languages(), self._keywords()), on_draft)

    def start(self, warm=True):
        try:
            self.config = self.load_config()
            if self.open_connection is None:
                import websockets.sync.client  # noqa: F401
        except SpeechError as error:
            return self._fail(f"{error.reason}: {error.detail}" if error.detail else error.reason)
        except ImportError as error:
            return self._fail(f"sdk_missing: {error}"[:200])
        self.pool = Pool(self.open_connection or (lambda: open_socket(self.config)))
        with self.lock:
            self.state, self.detail = "ready", ""
        if warm:
            threading.Thread(target=self.pool.warm, name="azurelive-warm", daemon=True).start()
        return True

    def status(self):
        return {**super().status(), "backend": "azurelive"}

    def stop(self):
        super().stop()
        if self.pool is not None:
            self.pool.close()


def socket_path():
    override = os.environ.get("AZURELIVE_SOCKET", "").strip()
    if override:
        return Path(override)
    return Path(os.environ["XDG_RUNTIME_DIR"]) / "azurelive-speech-service" / "api.sock"


def serve():
    path = socket_path()
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    if path.exists():
        path.unlink()
    service = Service()
    ok = service.start()
    print(f"azurelive-speech-service: {service.state}" + ("" if ok else f" ({service.detail})"), flush=True)
    os.umask(0o077)
    server = base.Server(str(path), base.make_handler(service))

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


def transcribe(pool, update, pcm, pace=0.1):
    """Send 16 kHz PCM in 100 ms pieces, `pace` seconds apart. Returns (text, error)."""
    recognition = LiveRecognition(pool, update)
    recognition.start()
    step = SAMPLE_RATE // 10 * 2
    for offset in range(0, len(pcm), step):
        recognition.write(pcm[offset:offset + step])
        time.sleep(pace)
    return recognition.finish()


def transcribe_file(path):
    import wave
    with wave.open(path, "rb") as wav:
        if wav.getframerate() != SAMPLE_RATE or wav.getnchannels() != 1 or wav.getsampwidth() != 2:
            print("needs a 16 kHz mono 16-bit WAV", file=sys.stderr)
            return 2
        pcm = wav.readframes(wav.getnframes())
    service = Service()
    if not service.start(warm=False):
        print(service.detail, file=sys.stderr)
        return 1
    update = session_update(service.config["deployment"], languages(), service._keywords())
    text, error = transcribe(service.pool, update, pcm)
    service.pool.close()
    if error:
        print(f"error: {error}", file=sys.stderr)
    print(text)
    return 0 if text and not error else 1


def probe():
    try:
        config = load_config()
        connection = Connection(open_socket(config))
        connection.send(session_update(config["deployment"], languages(), []))
        deadline = time.monotonic() + CONNECT_TIMEOUT_S
        result = "no answer"
        while time.monotonic() < deadline:
            event = connection.receive(timeout=1)
            if event and event.get("type") in ("session.updated", "error"):
                result = "ready" if event["type"] == "session.updated" else str((event.get("error") or {}).get("code"))
                break
        connection.close()
    except SpeechError as error:
        result = f"{error.reason}: {error.detail}"
    except Exception as error:
        result = f"{type(error).__name__}: {error}"[:200]
    print(f"session: {result}\nlanguages: {','.join(languages())}")
    return 0 if result == "ready" else 1


def main(argv):
    command = argv[1] if len(argv) > 1 else "serve"
    if command == "serve":
        serve()
        return 0
    if command == "probe":
        return probe()
    if command == "status":
        os.environ["AZURE_SPEECH_SOCKET"] = str(socket_path())  # the shared client call reads this one
        try:
            print(json.dumps(base.client_call("status"), ensure_ascii=False))
            return 0
        except (OSError, SpeechError) as error:
            print(json.dumps({"state": "stopped", "error": str(error)}, ensure_ascii=False))
            return 1
    if command == "transcribe" and len(argv) > 2:
        return transcribe_file(argv[2])
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
