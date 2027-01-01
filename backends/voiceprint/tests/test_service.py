import json
import os
import socket
import stat
import sys
import tempfile
import threading
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import service  # noqa: E402

try:
    import numpy as np
except ImportError:
    np = None


class Fixed:
    """Stands in for the memory: a similarity per reading."""

    def __init__(self, sims):
        self.sims = sims

    def similarity(self, reading, vector):
        return self.sims.get("".join(reading))

    def remembered(self, reading):
        return 1 if "".join(reading) in self.sims else 0


LANES = [("a", service.fork_experiment.tokens("我们，用她的")), ("b", service.fork_experiment.tokens("我们用他的"))]


class Votes(unittest.TestCase):
    def test_votes_only_when_clearly_ahead(self):
        base, spots = service.spots_of(LANES)
        def cast(sims, vectors=(object(),)):
            return service.votes(LANES, vectors, base, spots, Fixed(sims))

        sure, detail = cast({"她": 0.5, "他": 0.9})
        self.assertEqual(sure, [{"engine": "b", "start": 3, "len": 1}])  # the comma is not counted
        self.assertEqual(detail, [[{"engine": "a", "start": 3, "len": 1, "remembered": 1, "similarity": 0.5},
                                   {"engine": "b", "start": 3, "len": 1, "remembered": 1, "similarity": 0.9}]])
        self.assertEqual(cast({"她": 0.50, "他": 0.53})[0], [])
        alone, detail = cast({"他": 0.9})
        self.assertEqual(alone, [])  # nothing to compare with
        self.assertNotIn("similarity", detail[0][0])
        self.assertEqual(cast({"她": 0.5, "他": 0.9}, (None,)), ([], []))

    def test_unknown_key_and_agreeing_lanes(self):
        it = service.Service(None, Fixed({}))
        self.assertFalse(it.handle({"op": "vote", "key": "1", "lanes": []})["ok"])
        it.encoded["1"] = None
        self.assertEqual(it.handle({"op": "vote", "key": "1", "lanes": [["a", "好"], ["b", "好。"]]})["votes"], [])


@unittest.skipIf(np is None, "numpy is not installed")
class MemoryFile(unittest.TestCase):
    def test_kept_across_restarts_and_private(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "memory.jsonl"
            first = service.Memory(path)
            first.add(("他",), np.array([1.0, 0.0], dtype=np.float32))
            self.assertEqual(stat.S_IMODE(os.stat(path).st_mode), 0o600)
            with open(path, "a", encoding="utf-8") as out:
                out.write('{"r": ["她"], "v"')  # cut short
            again = service.Memory(path)
            self.assertAlmostEqual(again.similarity(("他",), np.array([1.0, 0.0], dtype=np.float32)), 1.0)
            self.assertIsNone(again.similarity(("她",), np.array([1.0, 0.0], dtype=np.float32)))


class Socket(unittest.TestCase):
    def test_one_line_in_one_line_out(self):
        with tempfile.TemporaryDirectory(dir="/tmp") as d:  # a Unix socket path has to be short
            path = os.path.join(d, "v.sock")
            with service.Server(path, service.Service(None, Fixed({}))) as server:
                threading.Thread(target=server.serve_forever, daemon=True).start()
                with socket.socket(socket.AF_UNIX) as client:
                    client.connect(path)
                    client.sendall(b'{"op":"vote","key":"9","lanes":[]}\n')
                    reply = json.loads(client.makefile().readline())
                server.shutdown()
            self.assertEqual(reply, {"ok": False, "error": "unknown key"})


if __name__ == "__main__":
    unittest.main()
