"""SenseVoice is never given more than LONG_AUDIO_S at once (needs numpy).

python3 -m unittest discover -s backends/asr/services/common
"""
import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import numpy as np  # noqa: E402

import local_asr_service as base  # noqa: E402


class SplitTest(unittest.TestCase):
    def test_every_piece_fits(self):
        engine = base.SenseVoiceEngine(directory=".")
        pieces = []
        engine._chunk = lambda samples: pieces.append(len(samples) / base.SAMPLE_RATE) or "x"
        noise = np.random.default_rng(0)
        for seconds in (3, 20, 20.1, 30, 45, 60, 120):
            pieces.clear()
            samples = noise.integers(-3000, 3000, int(seconds * base.SAMPLE_RATE), dtype="<i2")
            engine.transcribe(samples.tobytes())
            self.assertLessEqual(max(pieces), base.LONG_AUDIO_S, seconds)
            self.assertAlmostEqual(sum(pieces), seconds, places=3)

    def test_no_space_between_chinese_pieces(self):
        self.assertEqual(base.join_pieces(["今天。", "", "明天", "ok", "go"]), "今天。明天ok go")


if __name__ == "__main__":
    unittest.main()
