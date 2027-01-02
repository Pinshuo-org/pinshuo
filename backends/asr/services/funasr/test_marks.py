import unittest

from funasr_asr_service import strip_marks


class StripMarks(unittest.TestCase):
    def test_removes_every_seen_form(self):
        for mark in ("[breath]", "<breath>", "<breath>>", "<[breath]", "<[breath>", "<>", "<[]", "<[strong>", "][strong>",
                     "<strong>", "</strong>", "/sil", "[brek]", "[bre]", "[endash]", "<asc>"):
            with self.subTest(mark=mark):
                self.assertEqual(strip_marks(f"今天{mark}很好。{mark}"), "今天很好。")

    def test_nested_and_repeated(self):
        self.assertEqual(strip_marks("<[breath]好，<[strong>][strong>重点</strong> /sil"), "好，重点")

    def test_english_spacing(self):
        self.assertEqual(strip_marks("be [breath] strong"), "be strong")
        self.assertEqual(strip_marks("be<strong>brave</strong>."), "be brave.")

    def test_keeps_ordinary_text(self):
        for text in ("strong breath", "a[0] < b > c", "[sigma]", "<asctime>", "/silent", "usr/sil", "**重点**"):
            with self.subTest(text=text):
                self.assertEqual(strip_marks(text), text)


if __name__ == "__main__":
    unittest.main()
