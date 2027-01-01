import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from fork_experiment import tokens  # noqa: E402
from fork_gate import count, evaluate, replay, rules  # noqa: E402


def utterance(uid, heard, final):
    return {"id": uid, "lanes": [("a", tokens(heard)), ("b", tokens(heard))], "final": tokens(final)}


class Gate(unittest.TestCase):
    def test_a_single_character_takes_its_neighbour(self):
        self.assertEqual(rules(tokens("点发步吧"), tokens("点发布吧")), [(1, ("发", "步"), ("发", "布"))])
        self.assertEqual(rules(tokens("用 hagi 吧"), tokens("用 Hagi 吧")), [(1, ("hagi",), ("Hagi",))])

    def test_the_sound_keeps_what_was_meant(self):
        # "a" sounds for the word that was misheard, "b" for the same letters meant as written
        sound = {"u1": [1.0, 0.0], "u2": [0.0, 1.0], "u3": [1.0, 0.0], "u4": [0.0, 1.0]}
        found = [utterance("u1", "打开服物", "打开服务"), utterance("u2", "这个服物", "这个服物"),
                 utterance("u3", "打开服物", "打开服务"), utterance("u4", "这个服物", "这个服物")]
        decisions = replay(found, lambda u, words, spans: [sound[u["id"]]] * len(spans))
        self.assertEqual([d["label"] for d in decisions], ["keep", "fix", "keep"])  # u1 had no rule yet; two lanes count once
        self.assertEqual(count(decisions, lambda d: True)["broke_right_text"], 2)
        last = decisions[-1]
        self.assertGreater(last["keep"], last["fix"])
        self.assertEqual(evaluate(decisions)["test"]["audio_gate"]["broke_right_text"], 0)

    def test_nothing_is_decided_from_the_same_utterance(self):
        self.assertEqual(replay([utterance("u1", "打开服物", "打开服务")], lambda u, w, s: [None] * len(s)), [])


if __name__ == "__main__":
    unittest.main()
