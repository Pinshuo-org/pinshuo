#!/usr/bin/env python3
"""Azure voice service: uses Azure Speech streaming recognition (Speech SDK) and serves the API v1 speech service.

Alongside Doubao, iFlytek and the local recognition services: the interface follows the `status`, `stats` and `speech.*` subset of the Doubao input service API v1,
the socket is at `$XDG_RUNTIME_DIR/azure-speech-service/api.sock`. `speech.press` starts recording the default microphone with `parec`
(16 kHz mono), and audio is pushed to Azure while it is recorded; interim results during speech are used as drafts, and after `speech.release` it waits for the last segment's result and gives the final text.
Audio is uploaded to Azure (US region). The key lives in `~/.config/azure-speech-service/credentials.env` and is not written into the repository.

Usage:
  azure_service.py serve                 resident service
  azure_service.py probe                 check parec, the Speech SDK and the key
  azure_service.py status                query the running service
  azure_service.py listen [SECONDS]      record the microphone for a few seconds through the running service and print the result (default 5 seconds)
  azure_service.py transcribe FILE.wav   push one 16 kHz mono WAV directly to Azure as a stream, without the service, and print the result

Phrase list: on each recognition, the vocabulary (the correct forms in `<vocabulary dir>/voice-terms/*.txt`, then the words in `<vocabulary dir>/hotwords/*.txt`) is passed to the recognizer as
Azure phrase hints (PhraseListGrammar), to improve hits on proper nouns and English terms; they only bias recognition and never force a rewrite.
The vocabulary directory comes from TAIJIE_VOCABULARY_DIR, default `$TAIJIE_HOME/vocabulary` (`~/.local/share/taijie-ime/vocabulary`). Vocabulary files are read-only;
changes take effect automatically on the next key press.

Environment variables: AZURE_SPEECH_KEY, AZURE_SPEECH_REGION (required; may come from credentials.env);
AZURE_SPEECH_LANGUAGES (default `zh-CN`: this model already recognizes mixed-in English and tests better than continuous language identification; list several languages to enable continuous language identification);
AZURE_SPEECH_PHRASES (`off` disables the phrase list), AZURE_SPEECH_PHRASE_LIMIT (maximum number of hints, default 500); AZURE_SPEECH_EXTRA_PHRASES (for transcribe experiments only, comma-separated);
AZURE_SPEECH_SOCKET, AZURE_SPEECH_SOURCE (recording device).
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
RESULT_WAIT_S = 15.0     # maximum wait for the final text after release
DEFAULT_LANGUAGES = "zh-CN"  # the zh-CN model itself recognizes English: mixed Chinese-English and pure English both test better than continuous language identification


def socket_path():
    override = os.environ.get("AZURE_SPEECH_SOCKET", "").strip()
    if override:
        return Path(override)
    return Path(os.environ["XDG_RUNTIME_DIR"]) / "azure-speech-service" / "api.sock"


def credentials_path():
    base = os.environ.get("XDG_CONFIG_HOME", "").strip() or str(Path.home() / ".config")
    return Path(base) / "azure-speech-service" / "credentials.env"


def load_credentials():
    """Returns (key, region). Environment variables take precedence, then credentials.env (KEY=VALUE lines). Raises SpeechError if missing."""
    values = {}
    path = credentials_path()
    if path.is_file():
        for line in path.read_text(encoding="utf-8").splitlines():
            line = line.strip()
            if line and not line.startswith("#") and "=" in line:
                name, value = line.split("=", 1)
                values[name.strip()] = value.strip().strip("'\"")
    key = os.environ.get("AZURE_SPEECH_KEY", "").strip() or values.get("AZURE_SPEECH_KEY", "")
    region = os.environ.get("AZURE_SPEECH_REGION", "").strip() or values.get("AZURE_SPEECH_REGION", "")
    if not key or not region:
        raise SpeechError("credentials_missing", f"set AZURE_SPEECH_KEY and AZURE_SPEECH_REGION in {path}")
    return key, region


def languages():
    raw = os.environ.get("AZURE_SPEECH_LANGUAGES", "").strip() or DEFAULT_LANGUAGES
    found = [part.strip() for part in raw.replace(";", ",").split(",") if part.strip()]
    return found or DEFAULT_LANGUAGES.split(",")


PHRASE_LIMIT = 500       # Azure's suggested upper limit on phrase list size
MAX_REQUEST_BYTES = 256 * 1024  # maximum size of one request line; a whole vocabulary pushed by the Gateway (at most 1000 entries) fits within this
MAX_PUSHED_PHRASES = 1000


def vocabulary_dir():
    override = os.environ.get("TAIJIE_VOCABULARY_DIR", "").strip()
    if override:
        return Path(override)
    home = os.environ.get("TAIJIE_HOME", "").strip()
    return (Path(home) if home else Path.home() / ".local" / "share" / "taijie-ime") / "vocabulary"


def phrase_limit():
    try:
        return max(0, int(os.environ.get("AZURE_SPEECH_PHRASE_LIMIT", "").strip() or PHRASE_LIMIT))
    except ValueError:
        return PHRASE_LIMIT


def phrases_enabled():
    return os.environ.get("AZURE_SPEECH_PHRASES", "").strip().lower() not in ("off", "0", "no", "false")


def _terms_of(kind, text):
    """ 误识别 ...` 的第一段，hotwords 取每行 `词 pinyin` 的词。`#` 行是注释。|words from vocabulary text: voice-terms takes the first field of each line `正确 | 误识别 ...` (the correct form); hotwords takes the word on each line `词 pinyin`. Lines starting with `#` are comments.| 误识别 ...` 的第一段，hotwords 取每行 `词 pinyin` 的词。`#` 行是注释。"""
    out = []
    for raw in text.splitlines():
        line = raw.strip() if kind == "voice-terms" else raw.split("#", 1)[0].strip()
        if not line or line.startswith("#"):
            continue
        term = line.split("|", 1)[0].strip() if kind == "voice-terms" else line.split(None, 1)[0]
        if term:
            out.append(term)
    return out


class PhraseSource:
    """phrases from the vocabulary directory, cached by file modification time: not re-read while the directory is unchanged. Unreadable files are skipped and do not fail recognition."""

    KINDS = ("voice-terms", "hotwords")  # English terms are mostly in voice-terms, so it goes first and is kept first when the limit is exceeded

    def __init__(self, directory=None):
        self.directory = Path(directory) if directory is not None else vocabulary_dir()
        self._stamp = None
        self._phrases = []

    def _files(self):
        files = []
        for kind in self.KINDS:
            folder = self.directory / kind
            try:
                names = sorted(folder.glob("*.txt"))
            except OSError:
                continue
            files.extend((kind, path) for path in names)
        return files

    def phrases(self, limit=None):
        limit = phrase_limit() if limit is None else limit
        files = self._files()
        try:
            stamp = tuple((str(path), path.stat().st_mtime_ns) for _kind, path in files)
        except OSError:
            stamp = None
        if stamp is None or stamp != self._stamp:
            seen, ordered = set(), []
            for kind, path in files:
                try:
                    text = path.read_text(encoding="utf-8")
                except (OSError, UnicodeDecodeError):
                    continue
                for term in _terms_of(kind, text):
                    if term not in seen:
                        seen.add(term)
                        ordered.append(term)
            self._phrases, self._stamp = ordered, stamp
        return self._phrases[:limit]


_FULLWIDTH = {"，": ", ", "。": ". ", "？": "? ", "！": "! ", "；": "; ", "：": ": "}


def _ascii_word(ch):
    return ch.isascii() and ch.isalnum()


def _has_cjk(text):
    return any("\u3400" <= ch <= "\u9fff" for ch in text)


def tidy_punctuation(text):
    """The zh-CN model puts full-width punctuation after English words. When the previous character is an English letter or digit, the next is English or the end, and no Chinese has appeared yet in this sentence,
    it is replaced with English punctuation (`deploy，the` → `deploy, the`); a trailing `Azure。` at the end of a Chinese sentence is left as is."""
    out = []
    sentence_start = 0
    for index, ch in enumerate(text):
        converted = None
        if ch in _FULLWIDTH and index > 0 and _ascii_word(text[index - 1]) and not _has_cjk(text[sentence_start:index]):
            rest = text[index + 1:].lstrip()
            if not rest or _ascii_word(rest[0]):
                converted = _FULLWIDTH[ch].rstrip() if not rest else _FULLWIDTH[ch]
        if ch in "。.？?！!":
            sentence_start = index + 1
        out.append(converted if converted is not None else ch)
    return "".join(out).replace("  ", " ")


def join_text(parts):
    """Join the final texts of the segments: add a space when the previous segment ends with an English letter, digit or punctuation and the next starts with an English letter or digit; nothing is added between Chinese."""
    out = ""
    for part in parts:
        part = part.strip()
        if not part:
            continue
        if out and (out[-1].isascii() and (out[-1].isalnum() or out[-1] in ".,;:!?")) \
                and part[0].isascii() and part[0].isalnum():
            out += " "
        out += part
    return tidy_punctuation(out)


class SpeechError(Exception):
    def __init__(self, reason, detail=None):
        super().__init__(reason)
        self.reason = reason
        self.detail = detail


class AzureRecognition:
    """One recognition: push PCM with `write`; after `finish`, wait for Azure to deliver the last segment. Callbacks run on the SDK thread.

    `on_draft(text)` is called on an interim result or when a segment is finalized; text is "finalized segments + the current unfinalized fragment".
    """

    def __init__(self, key, region, language_list, on_draft=None, phrases=()):
        import azure.cognitiveservices.speech as speechsdk
        self.sdk = speechsdk
        self.on_draft = on_draft
        self.lock = threading.Lock()
        self.segments = []
        self.partial = ""
        self.error = None
        self.stopped = threading.Event()
        self.closed = False

        fmt = speechsdk.audio.AudioStreamFormat(samples_per_second=SAMPLE_RATE, bits_per_sample=16, channels=1)
        self.push = speechsdk.audio.PushAudioInputStream(fmt)
        audio = speechsdk.audio.AudioConfig(stream=self.push)
        if len(language_list) > 1:
            config = speechsdk.SpeechConfig(
                endpoint=f"wss://{region}.stt.speech.microsoft.com/speech/universal/v2", subscription=key)
            config.set_property(speechsdk.PropertyId.SpeechServiceConnection_LanguageIdMode, "Continuous")
            auto = speechsdk.languageconfig.AutoDetectSourceLanguageConfig(languages=language_list)
            self.recognizer = speechsdk.SpeechRecognizer(speech_config=config, audio_config=audio,
                                                         auto_detect_source_language_config=auto)
        else:
            config = speechsdk.SpeechConfig(subscription=key, region=region)
            self.recognizer = speechsdk.SpeechRecognizer(speech_config=config, audio_config=audio,
                                                         language=language_list[0])
        if phrases:
            grammar = speechsdk.PhraseListGrammar.from_recognizer(self.recognizer)
            for phrase in phrases:
                grammar.addPhrase(phrase)
        self.recognizer.recognizing.connect(self._on_recognizing)
        self.recognizer.recognized.connect(self._on_recognized)
        self.recognizer.session_stopped.connect(lambda _evt: self.stopped.set())
        self.recognizer.canceled.connect(self._on_canceled)

    def start(self):
        self.recognizer.start_continuous_recognition()

    def _draft_text(self):
        return join_text(self.segments + [self.partial])

    def _notify(self):
        if self.on_draft is not None:
            text = self._draft_text()
            if text:
                self.on_draft(text)

    def _on_recognizing(self, evt):
        with self.lock:
            self.partial = evt.result.text or ""
        self._notify()

    def _on_recognized(self, evt):
        reason = evt.result.reason
        with self.lock:
            self.partial = ""
            if reason == self.sdk.ResultReason.RecognizedSpeech and evt.result.text:
                self.segments.append(evt.result.text)
        self._notify()

    def _on_canceled(self, evt):
        details = evt.cancellation_details
        if details.reason == self.sdk.CancellationReason.Error:
            with self.lock:
                self.error = f"{details.error_code}: {details.error_details}"[:200]
        self.stopped.set()

    def write(self, pcm):
        if not self.closed:
            self.push.write(pcm)

    def close_input(self):
        if not self.closed:
            self.closed = True
            self.push.close()

    def finish(self, timeout=RESULT_WAIT_S):
        """Close the input and wait for Azure to finish. Returns (final text, error or None)."""
        self.close_input()
        finished = self.stopped.wait(timeout)
        try:
            self.recognizer.stop_continuous_recognition_async()
        except Exception:
            pass
        with self.lock:
            text = join_text(self.segments)
            error = self.error
        if not finished and not error:
            error = "timeout"
        return text, error

    def cancel(self):
        self.closed = True
        try:
            self.push.close()
        except Exception:
            pass
        try:
            self.recognizer.stop_continuous_recognition_async()
        except Exception:
            pass


class ParecRecorder:
    """Records 16 kHz mono s16le from PulseAudio/PipeWire with `parec`, handing it to `sink(bytes)` as it records, and keeps a timing record."""

    def __init__(self, sink, source=None):
        self.sink = sink
        self.source = source if source is not None else os.environ.get("AZURE_SPEECH_SOURCE", "").strip()
        self.proc = None
        self.reader = None
        self.total = 0
        self.lock = threading.Lock()

    def start(self):
        if not shutil.which("parec"):
            raise SpeechError("recorder_missing", "parec is not installed")
        cmd = ["parec", "--format=s16le", f"--rate={SAMPLE_RATE}", "--channels=1", "--latency-msec=50"]
        if self.source:
            cmd.append(f"--device={self.source}")
        try:
            self.proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, bufsize=0)
        except OSError as error:
            raise SpeechError("recorder_failed", str(error)) from None
        self.reader = threading.Thread(target=self._read_loop, args=(self.proc,), name="azure-recorder", daemon=True)
        self.reader.start()

    def _read_loop(self, proc):
        limit = int(MAX_AUDIO_S * BYTES_PER_SECOND)
        try:
            while True:
                chunk = proc.stdout.read(3200)
                if not chunk:
                    break
                with self.lock:
                    if self.total >= limit:
                        continue
                    self.total += len(chunk)
                self.sink(chunk)
        except (OSError, ValueError):
            pass

    def stop(self):
        """Stop recording; return the number of bytes recorded."""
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
        with self.lock:
            return self.total


def audio_push_enabled():
    """Audio is pushed by the Gateway (Pinshuo decision 0045; the adapter backend starts with --audio-input and the container entrypoint sets ASR_AUDIO_INPUT=1): parec no longer records the microphone."""
    return os.environ.get("ASR_AUDIO_INPUT", "").strip() not in ("", "0")


class PushRecorder:
    """Audio is pushed in through `speech.audio` (the adapter backend orders it by offset and sends it in sequence) and handed to `sink(bytes)` (Azure's push input). Interface matches ParecRecorder."""

    def __init__(self, sink, source=None):
        self.sink = sink
        self.total = 0
        self.closed = False
        self.lock = threading.Lock()

    def start(self):
        pass

    def feed(self, pcm):
        limit = int(MAX_AUDIO_S * BYTES_PER_SECOND)
        with self.lock:
            if self.closed or self.total >= limit:
                return
            pcm = pcm[: limit - self.total]
            self.total += len(pcm)
        self.sink(pcm)

    def stop(self):
        """Stop receiving; return the number of bytes received."""
        with self.lock:
            self.closed = True
            return self.total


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
    if len(pcm) % 2 or len(pcm) > 4096:
        raise SpeechError("invalid_request")
    return pcm


class Session:
    """One speech.press .. speech.ack/cancel exchange."""

    def __init__(self, session_id, owner, recorder, recognition):
        self.id = session_id
        self.owner = owner
        self.recorder = recorder
        self.recognition = recognition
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
        if self.released and self.released_at is not None and (time.monotonic() - self.released_at) >= RESULT_WAIT_S + 2:
            self.failure = "timeout"
            return {"kind": "failure", "reason": "timeout"}
        if self.draft:
            return {"kind": "draft", "text": self.draft}
        return {"kind": "pending"}


class Service:
    def __init__(self, recognition_factory=None, recorder_factory=None, credentials=None):
        self.recognition_factory = recognition_factory or self._default_recognition
        self.recorder_factory = recorder_factory or (PushRecorder if audio_push_enabled() else ParecRecorder)
        self.credentials = credentials or load_credentials
        self.state, self.detail = "starting", ""
        self.current = None
        self.issued = 0
        self.lock = threading.Lock()
        self.processed = self.transcribed = 0
        self.audio_seconds = 0.0
        self.key = self.region = None
        self.phrase_source = PhraseSource()
        self.pushed_phrases = None  # vocabulary pushed by the Gateway; None means none has been received yet, so the files in the vocabulary directory are used

    def _phrases(self):
        if not phrases_enabled():
            return []
        try:
            pushed = self.pushed_phrases
            if pushed is not None:  # a vocabulary has been received from the Gateway and takes precedence (an empty one counts too: the Gateway said there are none)
                return pushed[:phrase_limit()]
            return self.phrase_source.phrases()
        except Exception:  # a vocabulary problem must not block dictation
            return []

    def set_vocabulary(self, params):
        """Gateway pushes a whole vocabulary (method vocabulary.set, params.phrases). It takes effect from the next recognition and does not affect the segment in progress."""
        phrases = params.get("phrases") if isinstance(params, dict) else None
        if not isinstance(phrases, list) or not all(isinstance(item, str) for item in phrases):
            raise SpeechError("invalid_vocabulary")
        seen, cleaned = set(), []
        for item in phrases:
            item = item.strip()
            if item and item not in seen:
                seen.add(item)
                cleaned.append(item)
            if len(cleaned) >= MAX_PUSHED_PHRASES:
                break
        with self.lock:
            self.pushed_phrases = cleaned
        return {"accepted": len(cleaned[:phrase_limit()]) if phrases_enabled() else 0}

    def _default_recognition(self, on_draft):
        return AzureRecognition(self.key, self.region, languages(), on_draft, self._phrases())

    def start(self):
        """Check that the key and SDK are ready; this step does not touch the network, so a wrong key only shows up at the first recognition."""
        try:
            self.key, self.region = self.credentials()
            if self.recognition_factory == self._default_recognition:
                import azure.cognitiveservices.speech  # noqa: F401
        except SpeechError as error:
            return self._fail(f"{error.reason}: {error.detail}" if error.detail else error.reason)
        except ImportError as error:
            return self._fail(f"sdk_missing: {error}"[:200])
        with self.lock:
            self.state, self.detail = "ready", ""
        return True

    def _fail(self, detail):
        with self.lock:
            self.state, self.detail = "failed", detail
        return False

    def status(self):
        with self.lock:
            activity = "idle"
            if self.state == "ready" and self.current is not None:
                activity = "recognizing" if self.current.released else "recording"
            return {
                "api": API,
                "state": self.state,
                "activity": activity,
                "features": ["speech", "usage_stats", "vocabulary"],
                "backend": "azure",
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

    def _on_draft(self, session, text):
        with self.lock:
            if self.current is session and not session.released and not session.cancelled:
                session.draft = text

    def _finish(self, session):
        """After release: stop recording, wait for Azure to deliver the last segment, and write the final result. Runs in its own thread and does not hold the service lock."""
        total = session.recorder.stop()
        seconds = total / BYTES_PER_SECOND
        text, error = "", None
        if total == 0:
            session.recognition.cancel()
            error = "no_audio"
        elif seconds < MIN_AUDIO_S:
            session.recognition.cancel()
        else:
            text, error = session.recognition.finish()
        with self.lock:
            if session.cancelled:
                return
            session.audio_seconds = seconds
            if text:
                session.final_text = text  # if there is a partial result, hand it over rather than lose it to a trailing timeout
            elif error:
                session.failure = error
            else:
                session.no_speech = True

    def handle(self, request, owner):
        method = request.get("method")
        if method == "status":
            return self.status()
        if method == "stats":
            return self.stats()
        if method == "vocabulary.set":
            return self.set_vocabulary(request.get("params"))
        with self.lock:
            if method == "speech.press":
                if self.state != "ready":
                    raise SpeechError("engine_unavailable", self.detail)
                if self.current is not None:
                    raise SpeechError("speech_busy")
                self.issued += 1
                holder = {}
                try:
                    recognition = self.recognition_factory(lambda text: self._on_draft(holder["session"], text))
                    recorder = self.recorder_factory(recognition.write)
                    session = Session(self.issued, owner, recorder, recognition)
                    holder["session"] = session
                    recognition.start()
                    recorder.start()  # if it cannot start, raise SpeechError and do not create the session
                except SpeechError:
                    raise
                except Exception as error:
                    raise SpeechError("engine_unavailable", f"{type(error).__name__}: {error}"[:200]) from None
                self.current = session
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
                        threading.Thread(target=self._finish, args=(current,), name="azure-finish", daemon=True).start()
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

        def stop():
            current.recorder.stop()
            current.recognition.cancel()

        threading.Thread(target=stop, name="azure-stop", daemon=True).start()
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
            current.recognition.cancel()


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


def serve():
    path = socket_path()
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    if path.exists():
        path.unlink()
    service = Service()
    ok = service.start()
    print(f"azure-speech-service: {service.state}" + ("" if ok else f" ({service.detail})"), flush=True)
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


def client_call(method, **params):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(10)
        client.connect(str(socket_path()))
        client.sendall(json_line({"method": method, **params}))
        reply = json.loads(client.makefile("rb").readline())
    if not reply["ok"]:
        raise SpeechError(reply["error"], reply.get("detail"))
    return reply["result"]


def listen_once(seconds=5.0):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(25)
        client.connect(str(socket_path()))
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
        released = time.monotonic()
        deadline = released + RESULT_WAIT_S + 3
        while time.monotonic() < deadline:
            res = rpc("speech.poll", session=sid)
            if res["kind"] in ("final", "no_speech"):
                rpc("speech.ack", session=sid)
                if res["kind"] == "final":
                    print(res["text"])
                    print(f"[after release {time.monotonic() - released:.2f}s to final text]", file=sys.stderr)
                    return 0
                print("no_speech", file=sys.stderr)
                return 1
            time.sleep(0.05)
    print("timeout", file=sys.stderr)
    return 1


def transcribe_file(path):
    import wave
    with wave.open(path, "rb") as wav:
        if wav.getframerate() != SAMPLE_RATE or wav.getnchannels() != 1 or wav.getsampwidth() != 2:
            print("needs a 16 kHz mono 16-bit WAV", file=sys.stderr)
            return 2
        pcm = wav.readframes(wav.getnframes())
    key, region = load_credentials()
    phrases = PhraseSource().phrases() if phrases_enabled() else []
    extra = [p.strip() for p in os.environ.get("AZURE_SPEECH_EXTRA_PHRASES", "").split(",") if p.strip()]  # for experiments only; not part of the resident service configuration
    recognition = AzureRecognition(key, region, languages(), None, extra + phrases)
    started = time.monotonic()
    recognition.start()
    for offset in range(0, len(pcm), 3200):  # 100 ms per chunk, pushed at real-time speed
        recognition.write(pcm[offset:offset + 3200])
        time.sleep(0.1)
    pushed = time.monotonic()
    text, error = recognition.finish()
    done = time.monotonic()
    print(f"[{len(pcm) / BYTES_PER_SECOND:.1f}s audio, pushed in {pushed - started:.2f}s, after pushing {done - pushed:.2f}s to final text]", file=sys.stderr)
    if error:
        print(f"error: {error}", file=sys.stderr)
    print(text)
    return 0 if text and not error else 1


def probe():
    parec = shutil.which("parec")
    try:
        import azure.cognitiveservices.speech as speechsdk
        sdk = f"installed {speechsdk.__version__}"
    except ImportError:
        sdk = "missing"
    try:
        _key, region = load_credentials()
        creds = f"ready (region {region})"
    except SpeechError:
        creds = f"missing ({credentials_path()})"
    phrase_count = len(PhraseSource().phrases()) if phrases_enabled() else 0
    print(f"parec: {parec or 'missing'}\nSpeech SDK: {sdk}\nkey: {creds}\nlanguages: {','.join(languages())}\n"
          f"phrase list: {'disabled' if not phrases_enabled() else f'{phrase_count} entries ({vocabulary_dir()})'}")
    return 0 if (parec and sdk != "missing" and not creds.startswith("missing")) else 1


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
