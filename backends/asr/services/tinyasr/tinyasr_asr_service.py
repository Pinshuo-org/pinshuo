#!/usr/bin/env python3
"""Speech recognition service over tinyasr (experimental, Pinshuo decision 0084): the Chinese model, which also handles
mixed Chinese and English, with the Gateway's vocabulary as hotwords.

Same session protocol as local_asr_service.py, plus `vocabulary.set`. The recognizer is GPL-3.0-or-later, so it is not
loaded here: it runs as its own program (backends/tinyasr, `pinshuo-tinyasr-decode`) and this service talks to it
through a pipe. Standard library only.

Usage: tinyasr_asr_service.py serve
"""
import os
import subprocess
import sys
import threading
from pathlib import Path

# Under python -I this file's directory is not on sys.path; the base class sits next to it in the image.
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import local_asr_service as base  # noqa: E402
from local_asr_service import SpeechError  # noqa: E402

MAX_WORDS = 1000  # the decoder's limit, and the most the Gateway sends
MAX_REQUEST_BYTES = 256 * 1024  # a whole vocabulary arrives as one request line


def socket_path():
    override = os.environ.get("TINYASR_ASR_SOCKET", "").strip()
    if override:
        return Path(override)
    return Path(os.environ["XDG_RUNTIME_DIR"]) / "tinyasr-asr-service" / "api.sock"


def model_dir():
    override = os.environ.get("TINYASR_MODEL_DIR", "").strip()
    if override:
        return Path(override)
    data = os.environ.get("XDG_DATA_HOME", "").strip() or str(Path.home() / ".local" / "share")
    return Path(data) / "pinshuo" / "tinyasr-models"


def num_threads():
    try:
        return max(1, int(os.environ.get("TINYASR_ASR_THREADS", "4")))
    except ValueError:
        return 4


class TinyAsrEngine:
    """The decoder process. Input is 16 kHz mono s16le bytes; output is text. A dead decoder is started again."""

    def __init__(self, directory=None, threads=None, command=None):
        self.directory = Path(directory) if directory else model_dir()
        self.threads = threads or num_threads()
        self.command = command or ["pinshuo-tinyasr-decode"]
        self.words = []
        self.proc = None
        self.lock = threading.Lock()  # one request on the pipe at a time

    def load(self):
        with self.lock:
            self._start()

    def _start(self):
        files = [self.directory / "zh.tzf", self.directory / "silero_vad.onnx"]
        for path in files:
            if not path.is_file():
                raise SpeechError("model_missing", f"{path} not found; run fetch-tinyasr.sh --models")
        try:
            self.proc = subprocess.Popen([*self.command, *map(str, files), str(self.threads)],
                                         stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        except OSError as error:
            raise SpeechError("decoder_missing", str(error)) from None
        if self._reply() != "ready":
            self._stop()
            raise SpeechError("decoder_failed")
        if self.words:
            self._send_words()

    def _stop(self):
        proc, self.proc = self.proc, None
        if proc is not None:
            proc.kill()
            proc.wait()
            for pipe in (proc.stdin, proc.stdout):
                try:
                    pipe.close()
                except OSError:  # unsent bytes to a dead decoder
                    pass

    def _reply(self):
        line = self.proc.stdout.readline()
        if not line.endswith(b"\n"):
            self._stop()
            raise SpeechError("decoder_died")
        return line[:-1].decode("utf-8", "replace")

    def _request(self, data):
        try:
            self.proc.stdin.write(data)
            self.proc.stdin.flush()
        except OSError:
            self._stop()
            raise SpeechError("decoder_died") from None
        reply = self._reply()
        if reply != "ok" and not reply.startswith("ok "):
            self._stop()
            raise SpeechError("decoder_failed")
        return reply[3:]

    def _send_words(self):
        self._request("".join([f"words {len(self.words)}\n", *(word + "\n" for word in self.words)]).encode("utf-8"))

    def set_words(self, phrases):
        """Replace the hotwords; returns how many were taken. Kept for a decoder that starts later."""
        cleaned = list(dict.fromkeys(word for word in (" ".join(p.split()) for p in phrases) if word))[:MAX_WORDS]
        with self.lock:
            self.words = cleaned
            if self.proc is not None:
                self._send_words()
        return len(cleaned)

    def transcribe(self, pcm):
        with self.lock:
            if self.proc is None or self.proc.poll() is not None:
                self._stop()
                self._start()
            return self._request(b"pcm %d\n" % len(pcm) + pcm).strip()


class TinyAsrService(base.Service):
    max_request_bytes = MAX_REQUEST_BYTES

    def handle(self, request, owner):
        if request.get("method") != "vocabulary.set":
            return super().handle(request, owner)
        params = request.get("params")
        phrases = params.get("phrases") if isinstance(params, dict) else None
        if not isinstance(phrases, list) or not all(isinstance(item, str) for item in phrases):
            raise SpeechError("invalid_vocabulary")
        return {"accepted": self.engine.set_words(phrases)}


def make_service(engine=None):
    return TinyAsrService(engine=engine or TinyAsrEngine(),
                          recorder_factory=base.default_recorder_factory("TINYASR_ASR_SOURCE"), backend="tinyasr")


def main(argv):
    if argv[1:] not in ([], ["serve"]):
        print(__doc__, file=sys.stderr)
        return 2
    base.serve(path=socket_path(), service=make_service(), label="tinyasr-asr-service")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
