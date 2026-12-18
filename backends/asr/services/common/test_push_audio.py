"""Tests for push-audio mode (decision 0045):`python3 -B common/test_push_audio.py`(run from the services directory).

No recognition model or microphone needed: the engine is replaced by a fake, and it only checks whether the audio sent through speech.audio can be recognized as a whole.
"""
import base64
import os
import sys
import time
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import local_asr_service as base  # noqa: E402


class FakeEngine:
    def __init__(self):
        self.seen = []

    def load(self):
        pass

    def transcribe(self, pcm):
        self.seen.append(len(pcm))
        return f"{len(pcm)} bytes"


def pcm_request(session, size, fill=1):
    data = base64.b64encode(bytes([fill]) * size).decode()
    return {"method": "speech.audio", "session": session, "params": {"data": data}}


class PushAudioTest(unittest.TestCase):
    def setUp(self):
        self.engine = FakeEngine()
        self.service = base.Service(engine=self.engine, recorder_factory=base.PushRecorder, draft_interval=0)
        self.service.start(background=False)

    def press(self, owner=1):
        return self.service.handle({"method": "speech.press"}, owner)["session"]

    def final(self, sid, owner=1):
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            result = self.service.handle({"method": "speech.poll", "session": sid}, owner)
            if result["kind"] in ("final", "no_speech"):
                return result
            time.sleep(0.02)
        self.fail("no final result received")

    def test_pushed_audio_is_recognised_as_one_utterance(self):
        sid = self.press()
        # The audio is sent over another connection (a different owner).
        for _ in range(5):
            self.service.handle(pcm_request(sid, 4000), owner=2)
        self.service.handle({"method": "speech.release", "session": sid}, 1)
        result = self.final(sid)
        self.assertEqual(result, {"kind": "final", "text": "20000 bytes"})
        self.service.handle({"method": "speech.ack", "session": sid}, 1)

    def test_audio_after_release_or_for_another_session_is_refused(self):
        sid = self.press()
        with self.assertRaises(base.SpeechError) as wrong:
            self.service.handle(pcm_request(sid + 1, 640), owner=2)
        self.assertEqual(wrong.exception.reason, "unknown_session")
        self.service.handle(pcm_request(sid, 4000), owner=2)
        self.service.handle({"method": "speech.release", "session": sid}, 1)
        with self.assertRaises(base.SpeechError) as late:
            self.service.handle(pcm_request(sid, 640), owner=2)
        self.assertEqual(late.exception.reason, "unknown_session")

    def test_bad_audio_is_rejected(self):
        sid = self.press()
        bad_requests = (
            {"method": "speech.audio", "session": sid},
            {"method": "speech.audio", "session": sid, "params": {"data": "not base64!"}},
            pcm_request(sid, 3),  # odd number of bytes
            pcm_request(sid, base.MAX_AUDIO_PART + 2),
        )
        for request in bad_requests:
            with self.assertRaises(base.SpeechError) as error:
                self.service.handle(request, owner=2)
            self.assertEqual(error.exception.reason, "invalid_request", request)

    def test_a_tap_with_no_audio_fails_as_no_audio(self):
        sid = self.press()
        self.service.handle({"method": "speech.release", "session": sid}, 1)
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            try:
                self.service.handle({"method": "speech.poll", "session": sid}, 1)
            except base.SpeechError as error:
                self.assertEqual(error.reason, "recognition_failed")
                return
            time.sleep(0.02)
        self.fail("did not fail")

    def test_default_recorder_follows_the_environment(self):
        os.environ["ASR_AUDIO_INPUT"] = "1"
        try:
            self.assertIs(base.default_recorder_factory("X"), base.PushRecorder)
        finally:
            del os.environ["ASR_AUDIO_INPUT"]
        self.assertIsNot(base.default_recorder_factory("X"), base.PushRecorder)


if __name__ == "__main__":
    unittest.main()
