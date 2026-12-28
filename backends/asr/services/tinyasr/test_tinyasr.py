"""The service against a stand-in decoder: no model, no network.  python3 -I -m unittest discover -s backends/asr/services/tinyasr"""
import os
import sys
import tempfile
import unittest
from pathlib import Path

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path[:0] = [HERE, os.path.join(HERE, "..", "common")]

import tinyasr_asr_service as tinyasr  # noqa: E402

# Answers with the number of hotwords it holds and the PCM length; dies on a recording of exactly 2 bytes.
FAKE = """
import sys
out, read = sys.stdout, sys.stdin.buffer
print("ready", flush=True)
words = 0
for line in iter(read.readline, b""):
    kind, n = line.split()
    if kind == b"words":
        words = [read.readline() for _ in range(int(n))]
        words = len(words)
        print("ok", flush=True)
    else:
        if len(read.read(int(n))) == 2:
            sys.exit(1)
        print(f"ok {words} {int(n)}", flush=True)
"""


class TinyAsrTest(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        for name in ("zh.tzf", "silero_vad.onnx"):
            Path(self.dir.name, name).write_bytes(b"x")
        self.engine = tinyasr.TinyAsrEngine(self.dir.name, command=[sys.executable, "-I", "-c", FAKE])
        self.addCleanup(self.engine._stop)
        self.service = tinyasr.make_service(self.engine)

    def set_words(self, words):
        return self.service.handle({"method": "vocabulary.set", "params": {"phrases": words}}, owner=1)

    def test_words_are_cleaned_kept_and_sent_again_to_a_new_decoder(self):
        self.assertEqual(self.set_words(["拼说", " two\nwords ", "拼说", "  "]), {"accepted": 2})  # before load
        self.engine.load()
        self.assertEqual(self.engine.transcribe(b"\0" * 8), "2 8")
        with self.assertRaises(tinyasr.SpeechError):
            self.engine.transcribe(b"\0\0")  # the decoder dies
        self.assertEqual(self.engine.transcribe(b"\0" * 4), "2 4")
        self.assertEqual(self.set_words([]), {"accepted": 0})
        self.assertEqual(self.engine.transcribe(b"\0" * 4), "0 4")

    def test_bad_vocabulary_and_missing_model(self):
        with self.assertRaises(tinyasr.SpeechError):
            self.set_words([1])
        Path(self.dir.name, "zh.tzf").unlink()
        with self.assertRaises(tinyasr.SpeechError) as raised:
            self.engine.load()
        self.assertEqual(raised.exception.reason, "model_missing")


if __name__ == "__main__":
    unittest.main()
