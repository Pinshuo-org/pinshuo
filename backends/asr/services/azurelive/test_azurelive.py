"""Tests for the Azure live-transcription service (decision 0077): `python3 -B azurelive/test_azurelive.py` (run from the services directory).

No network, key or third-party package needed: the WebSocket is a fake that answers like the service.
"""
import array
import base64
import json
import math
import os
import queue
import sys
import time
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import azurelive_service as live  # noqa: E402

PREFIX = "conversation.item.input_audio_transcription."


class FakeSocket:
    """Answers a commit with a delta and a completed event whose text is the number of bytes received."""

    def __init__(self, die_after=None, error_code=None):
        self.die_after = die_after  # fail on the send after this many appends
        self.error_code = error_code
        self.sent = []
        self.buffer = 0
        self.events = queue.Queue()
        self.closed = False

    def send(self, text):
        event = json.loads(text)
        if self.closed:
            raise ConnectionError("closed")
        if event["type"] == "input_audio_buffer.append":
            if self.die_after is not None and len(self.of("input_audio_buffer.append")) >= self.die_after:
                self.closed = True
                raise ConnectionError("broken")
            self.buffer += len(base64.b64decode(event["audio"]))
        self.sent.append(event)
        if event["type"] == "input_audio_buffer.commit":
            if self.error_code:
                self.events.put({"type": "error", "error": {"code": self.error_code}})
            else:
                self.events.put({"type": PREFIX + "delta", "delta": "half"})
                self.events.put({"type": PREFIX + "completed", "transcript": f"{self.buffer} bytes"})
            self.buffer = 0
        elif event["type"] == "input_audio_buffer.clear":
            self.buffer = 0
            self.events.put({"type": "input_audio_buffer.cleared"})

    def recv(self, timeout=None):
        if self.closed:
            raise ConnectionError("closed")
        try:
            return json.dumps(self.events.get(timeout=timeout) if timeout else self.events.get_nowait())
        except queue.Empty:
            raise TimeoutError from None

    def close(self):
        self.closed = True

    def of(self, kind):
        return [event for event in self.sent if event["type"] == kind]


class ServiceTest(unittest.TestCase):
    def service(self, *sockets):
        self.opened = list(sockets) or [FakeSocket()]
        waiting = iter(self.opened)
        config = lambda: {"endpoint": "https://example.invalid", "key": "k", "deployment": "dep"}
        service = live.Service(recorder_factory=live.base.PushRecorder, config=config, open_connection=lambda: next(waiting))
        self.assertTrue(service.start(warm=False))
        self.addCleanup(service.stop)
        return service

    def say(self, service, size=32000):
        sid = service.handle({"method": "speech.press"}, 1)["session"]
        for offset in range(0, size, 3000):
            data = base64.b64encode(bytes(min(3000, size - offset))).decode()
            service.handle({"method": "speech.audio", "session": sid, "params": {"data": data}}, 2)
        service.handle({"method": "speech.release", "session": sid}, 1)
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            result = service.handle({"method": "speech.poll", "session": sid}, 1)
            if result["kind"] in ("final", "no_speech"):
                if result["kind"] == "final":
                    service.handle({"method": "speech.ack", "session": sid}, 1)
                return result
            time.sleep(0.01)
        self.fail("no final result")

    def test_audio_is_upsampled_and_the_transcript_returned(self):
        service = self.service()
        service.handle({"method": "vocabulary.set", "params": {"phrases": ["拼说", "bad<word", "Kubernetes"]}}, 1)
        self.assertEqual(self.say(service), {"kind": "final", "text": "47976 bytes"})  # 1 s: 16000 samples in, 23988 out
        update = self.opened[0].of("session.update")[0]["session"]["audio"]["input"]
        self.assertIsNone(update["turn_detection"])
        self.assertEqual(update["format"], {"type": "audio/pcm", "rate": 24000})
        self.assertEqual(update["transcription"], {"model": "dep", "languages": ["zh", "en"], "keywords": ["拼说", "Kubernetes"]})

    def test_one_connection_serves_utterances_in_turn(self):
        service = self.service()
        for _ in range(3):
            self.say(service)
        self.assertEqual(len(self.opened[0].of("input_audio_buffer.commit")), 3)
        self.assertEqual(len(self.opened[0].of("session.update")), 1)

    def test_a_broken_connection_gets_the_whole_utterance_again(self):
        service = self.service(FakeSocket(die_after=3), FakeSocket())
        self.assertEqual(self.say(service), {"kind": "final", "text": "47976 bytes"})

    def test_a_rate_limit_is_reported_and_not_retried(self):
        service = self.service(FakeSocket(error_code="rate_limit_exceeded"), FakeSocket())
        with self.assertRaises(live.SpeechError) as error:
            self.say(service)
        self.assertEqual((error.exception.reason, error.exception.detail), ("recognition_failed", "rate_limited"))
        self.assertEqual(self.opened[1].sent, [])

    def test_a_tap_clears_the_buffer_and_keeps_the_connection(self):
        service = self.service()
        self.assertEqual(self.say(service, size=3200), {"kind": "no_speech"})
        deadline = time.monotonic() + 3
        while service.pool.idle is None and time.monotonic() < deadline:
            time.sleep(0.01)
        self.say(service)
        self.assertEqual(len(self.opened[0].of("input_audio_buffer.clear")), 1)

    def test_upsampling_keeps_a_tone_and_does_not_depend_on_the_pieces(self):
        def tone(rate, count):
            return [round(10000 * math.sin(2 * math.pi * 1000 * i / rate)) for i in range(count)]

        pcm = array.array("h", tone(16000, 1600)).tobytes()
        whole = live.Upsampler().feed(pcm)
        pieces = live.Upsampler()
        self.assertEqual(b"".join(pieces.feed(pcm[i:i + 14]) for i in range(0, len(pcm), 14)), whole)
        out = array.array("h", whole).tolist()
        self.assertGreater(len(out), 2370)  # 100 ms, less the few samples the filter still waits for
        self.assertLess(max(abs(a - b) for a, b in list(zip(out, tone(24000, len(out))))[24:]), 100)

    def test_missing_configuration_is_reported(self):
        os.environ["XDG_CONFIG_HOME"] = "/nonexistent"
        self.addCleanup(os.environ.pop, "XDG_CONFIG_HOME")
        service = live.Service(recorder_factory=live.base.PushRecorder)
        self.assertFalse(service.start(warm=False))
        self.assertIn("credentials_missing", service.detail)


if __name__ == "__main__":
    unittest.main()
