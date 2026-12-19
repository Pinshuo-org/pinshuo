import array
import json
import math
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import voice_analysis as va  # noqa: E402

RATE = va.RATE


def tone(seconds, amp, freq=220.0):
    n = int(seconds * RATE)
    return [int(amp * math.sin(2 * math.pi * freq * i / RATE)) for i in range(n)]


def pcm(samples):
    a = array.array("h", samples)
    if sys.byteorder == "big":
        a.byteswap()
    return a.tobytes()


def noise(seconds, amp):
    # deterministic pseudo noise
    x, out = 12345, []
    for _ in range(int(seconds * RATE)):
        x = (x * 1103515245 + 12345) & 0x7FFFFFFF
        out.append(int(amp * ((x / 0x7FFFFFFF) * 2 - 1)))
    return out


class Acoustics(unittest.TestCase):
    def test_speech_between_silences(self):
        a = va.acoustics(pcm(noise(0.5, 20) + tone(2.0, 8000) + noise(0.5, 20)))
        self.assertAlmostEqual(a["duration_s"], 3.0, places=2)
        self.assertAlmostEqual(a["voiced_s"], 2.0, delta=0.1)
        self.assertAlmostEqual(a["speech_ratio"], 2 / 3, delta=0.05)
        self.assertGreater(a["snr_db"], 30)
        self.assertEqual(a["pauses"], 0)
        self.assertEqual(a["clipping_ratio"], 0.0)

    def test_pause_inside_speech_is_counted_short_gap_is_not(self):
        audio = tone(1.0, 8000) + noise(0.08, 20) + tone(1.0, 8000) + noise(0.8, 20) + tone(1.0, 8000)
        a = va.acoustics(pcm(audio))
        self.assertEqual(a["pauses"], 1)
        self.assertAlmostEqual(a["longest_pause_s"], 0.8, delta=0.05)

    def test_clipping(self):
        a = va.acoustics(pcm(tone(1.0, 32767, 100.0) + noise(0.5, 10)))
        self.assertGreater(a["clipping_ratio"], va.CLIPPING_RATIO)

    def test_quiet_voice_is_low_level(self):
        a = va.acoustics(pcm(noise(0.3, 3) + tone(1.5, 150) + noise(0.3, 3)))
        self.assertLess(a["level_dbfs"], va.LOW_LEVEL_DBFS)

    def test_pure_silence_and_empty(self):
        a = va.acoustics(pcm([0] * RATE))
        self.assertEqual(a["voiced_s"], 0.0)
        self.assertIsNone(a["level_dbfs"])
        self.assertEqual(va.acoustics(b"")["duration_s"], 0.0)

    def test_no_snr_without_any_silence(self):
        a = va.acoustics(pcm(tone(1.0, 8000)))
        self.assertIsNone(a["snr_db"])


class Text(unittest.TestCase):
    def test_units(self):
        self.assertEqual(va.text_units("你好 world, hello"), (2, 2))

    def test_rate_needs_enough_material(self):
        self.assertIsNone(va.speaking_rate("你好", 5.0))
        self.assertIsNone(va.speaking_rate("今天天气很好我们出去走走", 1.0))
        self.assertEqual(va.speaking_rate("今天天气很好我们出去走走", 4.0), (3.0, "zh_chars_per_s"))
        value, unit = va.speaking_rate("one two three four five six", 3.0)
        self.assertEqual((value, unit), (120.0, "en_words_per_min"))

    def test_agreement(self):
        self.assertIsNone(va.agreement(["only one"]))
        self.assertEqual(va.agreement(["今天，天气", "今天天气"]), 1.0)
        self.assertLess(va.agreement(["今天天气很好", "完全不同的句子啊"]), 0.5)

    def test_confusions_only_short_replacements(self):
        self.assertEqual(va.confusions("我用拼说输入", "我用品说输入"), [("拼", "品")])
        self.assertEqual(va.confusions("hello world", "hello world"), [])
        # a whole rewrite is not a confusion
        self.assertEqual(va.confusions("今天天气很好我们出去", "abcdefghijk"), [])
        # a pure insertion or deletion is not one either
        self.assertEqual(va.confusions("你好吗", "你好"), [])


def event(seq, uid, kind="speech", **extra):
    e = {"type": kind, "boot_id": "b1", "seq": seq, "time_unix_ms": 1, "utterance_id": uid}
    if kind == "speech":
        e.update({"text": "我用拼说输入", "selection": "auto_agreed", "lanes": [{"engine_id": "a", "text": "我用拼说输入"}]})
    e.update(extra)
    return e


UID1 = "20261201T100000Z-aaaaaaaa"
UID2 = "20261202T100000Z-bbbbbbbb"


def write_events(directory, name, events, extra_lines=()):
    with open(Path(directory) / name, "w", encoding="utf-8") as f:
        for line in extra_lines:
            f.write(line + "\n")
        for e in events:
            f.write(json.dumps(e, ensure_ascii=False) + "\n")


class Events(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)

    def test_loading_dedups_skips_markers_and_attaches_corrections(self):
        e1 = event(1, UID1)
        write_events(self.dir.name, "events-2026-12-01.jsonl", [
            e1, e1,
            event(2, "", kind="pinyin"),
            {"type": "correction", "boot_id": "b1", "seq": 3, "target_seq": 1, "kind": "rechosen", "text": "我用拼说输入法"},
            event(4, UID2, kind="speech_miss", kind_="x"),
            {"type": "speech", "boot_id": "b1", "seq": 5, "text": "no id"},
        ], extra_lines=["not json", json.dumps({"type": "boot_changed"}), json.dumps({"type": "gap"})])
        events = va.load_events(self.dir.name)
        self.assertEqual([e["utterance_id"] for e in events], [UID1, UID2])
        self.assertEqual(len(events[0]["corrections"]), 1)
        self.assertEqual(events[1]["corrections"], [])

    def test_since(self):
        write_events(self.dir.name, "events-2026-12-01.jsonl", [event(1, UID1), event(2, UID2)])
        self.assertEqual([e["utterance_id"] for e in va.load_events(self.dir.name, "2026-12-02")], [UID2])

    def test_audio_path(self):
        self.assertEqual(va.audio_path("/a", UID1), Path("/a/2026-12-01") / (UID1 + ".opus"))

    def test_corrected_text_and_flags_text_only(self):
        e = event(1, UID1, lanes=[{"engine_id": "a", "text": "我用品说输入"}, {"engine_id": "b", "text": "完全不同"}], selection="human_confirm")
        e["corrections"] = [{"kind": "rechosen", "text": "我用拼说输入法"}, {"kind": "undone_by_backspace"}]
        row = va.analyse(e, None)
        self.assertEqual(row["text"], "我用拼说输入法")
        self.assertEqual(row["corrections"], ["rechosen", "undone_by_backspace"])
        for flag in ("engines_disagree", "corrected", "person_chose_between_engines"):
            self.assertIn(flag, row["flags"])
        self.assertIsNone(row["audio"])
        self.assertNotIn("acoustics", row)

    def test_miss_row(self):
        e = event(1, UID1, kind="speech_miss")
        e["kind"] = "no_speech"
        e["corrections"] = []
        row = va.analyse(e, None)
        self.assertEqual(row["flags"], ["miss_no_speech"])

    def test_missing_audio_file_is_noted(self):
        e = event(1, UID1)
        e["corrections"] = []
        row = va.analyse(e, self.dir.name)
        self.assertTrue(row["audio_missing"])

    def test_flags_from_audio_use_the_decoder(self):
        d = Path(self.dir.name)
        (d / "2026-12-01").mkdir()
        (d / "2026-12-01" / (UID1 + ".opus")).write_bytes(b"x")
        e = event(1, UID1, text="今天天气很好我们出去走走", lanes=[])
        e["corrections"] = []
        slow = pcm(noise(0.3, 3) + tone(6.0, 8000) + noise(0.3, 3))
        row = va.analyse(e, d, decode=lambda path: slow)
        self.assertIn("slow", row["flags"])
        self.assertEqual(row["rate"]["unit"], "zh_chars_per_s")

        def broken(path):
            raise RuntimeError("no decoder")

        row = va.analyse(e, d, decode=broken)
        self.assertEqual(row["audio_error"], "no decoder")


class Summary(unittest.TestCase):
    def rows(self):
        out = []
        for i, heard in enumerate(["我用品说输入", "品说真好用", "拼说很好", "品说"]):
            e = event(i, "2026120%dT100000Z-0000000%d" % (1 + i % 2, i), text=["我用拼说输入", "拼说真好用", "拼说很好", "拼说"][i],
                      lanes=[{"engine_id": "a", "text": heard}])
            e["corrections"] = []
            out.append(va.analyse(e, None))
        return out

    def test_recurring_confusions_and_days(self):
        s = va.summarise(self.rows())
        self.assertEqual(s["recurring_confusions"][0], {"chosen": "拼", "heard": "品", "times": 3})
        self.assertEqual(sorted(s["by_day"]), ["2026-12-01", "2026-12-02"])
        self.assertEqual(s["overall"]["utterances"], 4)

    def test_report_names_the_command_and_stays_modest(self):
        rows = self.rows()
        report = va.report_markdown(rows, va.summarise(rows))
        self.assertIn("pinshuo voice-term add 拼 品", report)
        self.assertIn("not a score", report)


class CommandLine(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.events = Path(self.dir.name) / "events"
        self.events.mkdir()
        self.out = Path(self.dir.name) / "out"

    def test_no_audio_end_to_end_and_private_output(self):
        write_events(self.events, "events-2026-12-01.jsonl", [event(1, UID1), event(2, UID2)])
        code = va.main(["--events-dir", str(self.events), "--no-audio", "--out", str(self.out)])
        self.assertEqual(code, 0)
        self.assertEqual(stat.S_IMODE(os.stat(self.out).st_mode), 0o700)
        for name in ("utterances.jsonl", "summary.json", "report.md"):
            self.assertEqual(stat.S_IMODE(os.stat(self.out / name).st_mode), 0o600)
        self.assertEqual(len((self.out / "utterances.jsonl").read_text().splitlines()), 2)
        self.assertEqual(json.loads((self.out / "summary.json").read_text())["overall"]["utterances"], 2)

    def test_nothing_to_analyse_is_an_error(self):
        self.assertEqual(va.main(["--events-dir", str(self.events), "--no-audio", "--out", str(self.out)]), 1)
        self.assertFalse(self.out.exists())

    @unittest.skipUnless(shutil.which("opusenc") and (shutil.which("ffmpeg") or shutil.which("opusdec")), "needs opusenc and a decoder")
    def test_real_opus_round_trip(self):
        audio = Path(self.dir.name) / "audio" / "2026-12-01"
        audio.mkdir(parents=True)
        raw = pcm(noise(0.4, 20) + tone(2.0, 8000) + noise(0.4, 20))
        subprocess.run(["opusenc", "--quiet", "--speech", "--bitrate", "8", "--raw", "--raw-rate", "16000", "--raw-chan", "1", "--raw-bits", "16", "-",
                        str(audio / (UID1 + ".opus"))], input=raw, check=True)
        write_events(self.events, "events-2026-12-01.jsonl", [event(1, UID1)])
        code = va.main(["--events-dir", str(self.events), "--audio-dir", str(Path(self.dir.name) / "audio"), "--out", str(self.out)])
        self.assertEqual(code, 0)
        row = json.loads((self.out / "utterances.jsonl").read_text().splitlines()[0])
        self.assertAlmostEqual(row["acoustics"]["duration_s"], 2.8, delta=0.1)
        self.assertAlmostEqual(row["acoustics"]["voiced_s"], 2.0, delta=0.2)


if __name__ == "__main__":
    unittest.main()
