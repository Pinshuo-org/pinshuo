import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from fork_experiment import forks, join, kind, tokens  # noqa: E402
from fork_memory import WordMemory, relative  # noqa: E402

SOUNDS = {"他": "ta", "她": "ta", "服": "fu", "务": "wu", "物": "wu"}


def sound(text):
    return "".join(SOUNDS.get(c, c) for c in text)


class Forks(unittest.TestCase):
    def test_tokens_drop_punctuation_and_keep_words(self):
        self.assertEqual(tokens("打开 HagiCode，好。"), ["打", "开", "HagiCode", "好"])
        self.assertEqual(join(["用", "git", "push", "吧"]), "用git push吧")

    def test_readings_and_truth_at_a_fork(self):
        lanes = [("a", tokens("语音识别服务")), ("b", tokens("语音识别服物")), ("c", tokens("语音识别服务"))]
        base, found = forks(lanes, tokens("语音识别服务"))
        self.assertEqual(base, tuple("语音识别服务"))
        self.assertEqual(found, [{"span": (5, 6), "readings": {("务",): ["a", "c"], ("物",): ["b"]}, "truth": ("务",)}])

    def test_an_inserted_word_is_a_fork_with_an_empty_reading(self):
        lanes = [("a", tokens("我想输入")), ("b", tokens("我想用输入"))]
        _, found = forks(lanes, tokens("我想用输入"))
        self.assertEqual(found[0]["readings"], {(): ["a"], ("用",): ["b"]})
        self.assertEqual(found[0]["truth"], ("用",))

    def test_kinds(self):
        self.assertEqual(kind([("他",), ("她",)], sound), "homophone")
        self.assertEqual(kind([("HagiCode",), ("hagi", "code")], sound), "writing")
        self.assertEqual(kind([("3",), ("三",)], sound), "writing")
        self.assertEqual(kind([(), ("用",)], sound), "insert_delete")
        self.assertEqual(kind([("hegic",), ("黑", "客")], sound), "mixed_zh_en")

    def test_word_memory_is_silent_until_it_has_seen_the_readings(self):
        memory, readings = WordMemory(), [("务",), ("物",)]
        self.assertEqual(memory.features(readings), [[0, 0], [0, 0]])
        memory.add(readings, ("物",))
        first, second = memory.features(readings)
        self.assertLess(first[0], 0)
        self.assertGreater(second[0], 0)

    def test_similarity_needs_two_remembered_readings(self):
        self.assertEqual(relative([0.9, None]), [0.0, 0.0])
        self.assertEqual(relative([0.5, 0.25, None]), [0.125, -0.125, 0.0])


if __name__ == "__main__":
    unittest.main()
