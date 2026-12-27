import array
import math
import sys
import unittest
from importlib.util import find_spec
from pathlib import Path
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from voice_coach import RATE, pitch_span, review, section


def audio_with_pause():
    pcm = array.array("h", [4000, -4000]) * RATE
    pcm = pcm[:RATE] + array.array("h", [0]) * (2 * RATE) + pcm[RATE:]
    if sys.byteorder == "big":
        pcm.byteswap()
    return pcm.tobytes()


class CoachTest(unittest.TestCase):
    def test_chinese_mixed_and_unclear_transcripts_get_no_english_feedback(self):
        pcm = audio_with_pause()
        for tag, text, expected in [
            ("Chinese", "这个版本明天下午发布。", "zh"),
            ("Chinese", "明天发布。 Please read the report first.", "mixed"),
            ("English", "Please read the report first. 明天发布。", "mixed"),
            ("English", "Hi.", "unknown"),
            ("", "Please read the report first.", "unknown"),
        ]:
            with self.subTest(tag=tag, expected=expected):
                result = review(pcm, lambda _: (tag, text))
                self.assertEqual(result, (expected, text, [], []))

    def test_silence_does_not_reach_the_recognizer(self):
        transcribe = Mock()
        self.assertEqual(review(b"\x00\x00" * 3 * RATE, transcribe), ("poor-audio", "", [], []))
        transcribe.assert_not_called()

    def test_work_practice_preserves_transcript_and_uses_the_recorded_pause(self):
        pcm = audio_with_pause()
        text = "I need to finish some stuff before the meeting."
        with patch("voice_coach.pitch_span", return_value=None):
            language, original, metrics, tips = review(pcm, lambda _: ("English", text), work=True)
        self.assertEqual((language, original), ("en", text))
        self.assertIn(("句中最长停顿", "2 秒"), metrics)
        self.assertIn("把停顿放在两个意思之间", tips[0])
        self.assertIn("「stuff」", tips[1])

    @unittest.skipUnless(find_spec("numpy"), "pitch measurement needs NumPy")
    def test_pitch_span_distinguishes_one_octave_from_silence(self):
        tone = array.array("h", (round(8000 * math.sin(math.tau * hz * i / RATE))
                                 for hz in (120, 240) for i in range(RATE)))
        if sys.byteorder == "big":
            tone.byteswap()
        self.assertAlmostEqual(pitch_span(tone.tobytes()), 12, delta=0.5)
        self.assertIsNone(pitch_span(b"\x00\x00" * RATE))

    def test_report_escapes_transcript_and_name_but_keeps_replay(self):
        report = section(Path('try <again>.wav'), b"\x00\x00", ("unknown", "<b>Test</b>", [], []))
        self.assertIn("try &lt;again&gt;.wav", report)
        self.assertIn("&lt;b&gt;Test&lt;/b&gt;", report)
        self.assertIn('controls preload="none" src="data:audio/wav;base64,', report)
        self.assertNotIn("<ol>", report)
