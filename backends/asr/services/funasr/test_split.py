"""No piece given to Fun-ASR-Nano may be longer than LONG_AUDIO_S (needs numpy).

python3 -m unittest discover -s backends/asr/services/funasr
"""
import os
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path[:0] = [HERE, os.path.join(HERE, "..", "common")]

import numpy as np  # noqa: E402

import funasr_asr_service as funasr  # noqa: E402


class SplitTest(unittest.TestCase):
    def test_every_piece_fits_the_model(self):
        engine = funasr.FunAsrEngine(directory=".")
        pieces = []
        engine._chunk = lambda samples: pieces.append(len(samples) / funasr.SAMPLE_RATE) or "x"
        noise = np.random.default_rng(0)
        for seconds in (3, 20, 20.1, 25, 28, 30, 45, 600):
            pieces.clear()
            samples = noise.integers(-3000, 3000, int(seconds * funasr.SAMPLE_RATE), dtype="<i2")
            engine.transcribe(samples.tobytes())
            self.assertLessEqual(max(pieces), funasr.LONG_AUDIO_S, seconds)
            self.assertAlmostEqual(sum(pieces), seconds, places=3)


if __name__ == "__main__":
    unittest.main()
