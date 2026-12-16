#!/usr/bin/env python3
"""Azure 语音服务：用 Azure Speech 的流式识别（Speech SDK），对外提供 API v1 语音服务。

和豆包、讯飞、本地识别服务并列：接口沿用豆包输入服务 API v1 的 `status`、`stats` 与 `speech.*` 子集，
socket 在 `$XDG_RUNTIME_DIR/azure-speech-service/api.sock`。按下 `speech.press` 开始用 `parec` 录默认麦克风
（16 kHz 单声道），音频边录边推给 Azure；说话期间的中间结果作为草稿，`speech.release` 后等最后一段结果并给出最终文本。
音频会上传到 Azure（美国区域）。密钥放在 `~/.config/azure-speech-service/credentials.env`，不写进仓库。

用法：
  azure_service.py serve                 常驻服务
  azure_service.py probe                 检查 parec、Speech SDK 和密钥
  azure_service.py status                查询正在运行的服务
  azure_service.py listen [SECONDS]      通过正在运行的服务录麦克风若干秒并打印结果（默认 5 秒）
  azure_service.py transcribe FILE.wav   不经服务，直接把一个 16 kHz 单声道 WAV 当流推给 Azure 并打印结果

短语表：每次识别把词表（`<词表目录>/voice-terms/*.txt` 里的正确写法，其次是 `<词表目录>/hotwords/*.txt` 里的词）作为
Azure 的短语提示（PhraseListGrammar）交给识别器，提高专有名词和英文术语的命中率；它只是偏置，不会强行改写。
词表目录来自 TAIJIE_VOCABULARY_DIR，默认 `$TAIJIE_HOME/vocabulary`（`~/.local/share/taijie-ime/vocabulary`）。词表文件只读，
文件变化后下一次按键自动生效。

环境变量：AZURE_SPEECH_KEY、AZURE_SPEECH_REGION（必需，可来自 credentials.env）；
AZURE_SPEECH_LANGUAGES（默认 `zh-CN`：这个模型本身就识别夹杂的英文，实测比连续语言识别准；写多种语言才启用连续语言识别）；
AZURE_SPEECH_PHRASES（`off` 关闭短语表）、AZURE_SPEECH_PHRASE_LIMIT（最多提示多少条，默认 500）；AZURE_SPEECH_EXTRA_PHRASES（仅 transcribe 试验用，逗号分隔）；
AZURE_SPEECH_SOCKET、AZURE_SPEECH_SOURCE（录音设备）。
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
RESULT_WAIT_S = 15.0     # 松开后等待最终文本的上限
DEFAULT_LANGUAGES = "zh-CN"  # zh-CN 模型本身就认英文：中英混说、纯英文实测都比连续语言识别准


def socket_path():
    override = os.environ.get("AZURE_SPEECH_SOCKET", "").strip()
    if override:
        return Path(override)
    return Path(os.environ["XDG_RUNTIME_DIR"]) / "azure-speech-service" / "api.sock"


def credentials_path():
    base = os.environ.get("XDG_CONFIG_HOME", "").strip() or str(Path.home() / ".config")
    return Path(base) / "azure-speech-service" / "credentials.env"


def load_credentials():
    """返回 (key, region)。环境变量优先，其次 credentials.env（KEY=VALUE 行）。缺失时抛 SpeechError。"""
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


PHRASE_LIMIT = 500       # Azure 建议的短语表规模上限
MAX_REQUEST_BYTES = 256 * 1024  # 一行请求的上限;Gateway 下发的整张词表(最多 1000 条)在这个范围内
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
    """词表文本里的词：voice-terms 取每行 `正确 | 误识别 ...` 的第一段，hotwords 取每行 `词 pinyin` 的词。`#` 行是注释。"""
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
    """词表目录里的短语，按文件修改时间缓存：目录不变就不重新读。读不了的文件跳过，不让识别失败。"""

    KINDS = ("voice-terms", "hotwords")  # 英文术语多在 voice-terms，先放，超过上限时先保住它们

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
    """zh-CN 模型会在英文词后面给全角标点。前一个字符是英文字母数字、后面是英文或结尾、且这一句里还没出现中文时，
    换成英文标点（`deploy，the` → `deploy, the`）；中文句子末尾的 `Azure。` 保持原样。"""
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
    """把各段最终文本接起来：前一段以英文字母数字或英文标点结尾、后一段以英文字母数字开头时补一个空格，中文之间不加。"""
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
    """一次识别：往 `write` 推 PCM，`finish` 后等 Azure 给完最后一段。回调在 SDK 线程里运行。

    `on_draft(text)` 在中间结果或某段定稿时被调用，text 是"已定稿各段 + 当前未定稿片段"。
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
        """关闭输入，等 Azure 处理完。返回 (最终文本, 错误或 None)。"""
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
    """用 `parec` 从 PulseAudio/PipeWire 录 16 kHz 单声道 s16le，边录边交给 `sink(bytes)`，同时留一份计时用。"""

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
        """停止录音，返回已录的字节数。"""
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
    """音频由 Gateway 推来(拼说决策 0045,适配后端以 --audio-input 启动,容器入口设 ASR_AUDIO_INPUT=1):不再用 parec 录麦克风。"""
    return os.environ.get("ASR_AUDIO_INPUT", "").strip() not in ("", "0")


class PushRecorder:
    """音频经 `speech.audio` 推进来(适配后端按偏移整理好、按序送来),交给 `sink(bytes)`(Azure 的推流输入)。接口与 ParecRecorder 一致。"""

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
        """停止接收，返回已收的字节数。"""
        with self.lock:
            self.closed = True
            return self.total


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
    if len(pcm) % 2 or len(pcm) > 4096:
        raise SpeechError("invalid_request")
    return pcm


class Session:
    """一次 speech.press .. speech.ack/cancel。"""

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
        self.pushed_phrases = None  # Gateway 下发的词表;None 表示还没收到过,用词表目录里的文件

    def _phrases(self):
        if not phrases_enabled():
            return []
        try:
            pushed = self.pushed_phrases
            if pushed is not None:  # 收到过 Gateway 的词表,以它为准(空表也算:Gateway 说"没有")
                return pushed[:phrase_limit()]
            return self.phrase_source.phrases()
        except Exception:  # 词表问题不能挡住听写
            return []

    def set_vocabulary(self, params):
        """Gateway 下发整张词表(方法 vocabulary.set,params.phrases)。下一次识别起生效,不影响正在进行的那一段。"""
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
        """检查密钥和 SDK 就绪；这一步不联网，密钥错误要到第一次识别才会暴露。"""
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
        """松开之后：停止录音，等 Azure 给完最后一段，写入最终结果。在自己的线程里运行，不占服务锁。"""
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
                session.final_text = text  # 有部分结果时宁可交出，不因为尾部超时而丢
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
                    recorder.start()  # 起不来就抛 SpeechError，不建会话
                except SpeechError:
                    raise
                except Exception as error:
                    raise SpeechError("engine_unavailable", f"{type(error).__name__}: {error}"[:200]) from None
                self.current = session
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
        """取消或拥有者断线：停止录音，丢弃结果。已持有 self.lock。"""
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
                    print(f"[松开后 {time.monotonic() - released:.2f}s 出最终文本]", file=sys.stderr)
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
            print("需要 16 kHz 单声道 16 位 WAV", file=sys.stderr)
            return 2
        pcm = wav.readframes(wav.getnframes())
    key, region = load_credentials()
    phrases = PhraseSource().phrases() if phrases_enabled() else []
    extra = [p.strip() for p in os.environ.get("AZURE_SPEECH_EXTRA_PHRASES", "").split(",") if p.strip()]  # 试验用，不属于常驻服务的配置
    recognition = AzureRecognition(key, region, languages(), None, extra + phrases)
    started = time.monotonic()
    recognition.start()
    for offset in range(0, len(pcm), 3200):  # 100 ms 一块，按真实速度推流
        recognition.write(pcm[offset:offset + 3200])
        time.sleep(0.1)
    pushed = time.monotonic()
    text, error = recognition.finish()
    done = time.monotonic()
    print(f"[{len(pcm) / BYTES_PER_SECOND:.1f}s 音频，推完 {pushed - started:.2f}s，推完后 {done - pushed:.2f}s 出最终文本]", file=sys.stderr)
    if error:
        print(f"错误: {error}", file=sys.stderr)
    print(text)
    return 0 if text and not error else 1


def probe():
    parec = shutil.which("parec")
    try:
        import azure.cognitiveservices.speech as speechsdk
        sdk = f"已安装 {speechsdk.__version__}"
    except ImportError:
        sdk = "缺失"
    try:
        _key, region = load_credentials()
        creds = f"就绪（区域 {region}）"
    except SpeechError:
        creds = f"缺失（{credentials_path()}）"
    phrase_count = len(PhraseSource().phrases()) if phrases_enabled() else 0
    print(f"parec: {parec or 'missing'}\nSpeech SDK: {sdk}\n密钥: {creds}\n语言: {','.join(languages())}\n"
          f"短语表: {'已关闭' if not phrases_enabled() else f'{phrase_count} 条（{vocabulary_dir()}）'}")
    return 0 if (parec and sdk != "缺失" and not creds.startswith("缺失")) else 1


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
