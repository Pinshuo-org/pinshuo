#!/usr/bin/env python3
"""The voiceprint vote (decision 0092): one more opinion at the forks of the choice card, from the sound.

The service remembers, for each reading the user confirmed, what that stretch of their voice sounded like (a vector of SenseVoiceSmall's
encoder). For a new utterance it cuts every fork out of the recording and votes for the reading whose memory is closest, when the
closest is clearly ahead of the next; otherwise it says nothing.

One request per connection on a Unix socket: a JSON line, for `encode` followed by `bytes` bytes of 16 kHz s16le mono audio; one JSON
line comes back. The memory file holds confirmed words and vectors of the user's voice: mode 0600, never sent anywhere. Nothing here
logs text or audio.

    service.py serve --socket PATH --model DIR --memory FILE
    service.py bootstrap --model DIR --memory FILE --events-dir DIR --audio-dir DIR   # learn from what was confirmed before
"""

import argparse
import base64
import collections
import json
import os
import socketserver
import sys
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.append(str(HERE.parent.parent / "tools" / "pinshuo-voice-analysis"))  # in the image the modules sit next to this file

import fork_experiment  # noqa: E402
import fork_memory  # noqa: E402

MARGIN = 0.05  # the closest reading must be this far ahead of the next (cosine similarity)
KEEP = 50  # vectors kept per reading, newest first out last
MAX_READINGS = 20000
ENCODED = 4  # recordings kept between `encode` and the requests that follow
MAX_AUDIO = 16000 * 2 * 120  # two minutes
MAX_HEADER = 256 * 1024


class Memory:
    """Vectors per confirmed reading (a tuple of tokens), appended to a JSON-lines file."""

    def __init__(self, path):
        self.path = Path(path)
        self.heard = collections.OrderedDict()
        lines = 0
        if self.path.is_file():
            import numpy as np

            for line in self.path.read_text(encoding="utf-8").splitlines():
                try:
                    row = json.loads(line)
                    self._put(tuple(row["r"]), np.frombuffer(base64.b64decode(row["v"]), dtype=np.float32))
                    lines += 1
                except (ValueError, KeyError, TypeError):
                    continue  # a line cut short by a stop in the middle of a write
        if lines > 2 * sum(len(v) for v in self.heard.values()):
            self._rewrite()

    def _put(self, reading, vector):
        self.heard.setdefault(reading, collections.deque(maxlen=KEEP)).append(vector)
        self.heard.move_to_end(reading)
        while len(self.heard) > MAX_READINGS:
            self.heard.popitem(last=False)

    @staticmethod
    def _line(reading, vector):
        return json.dumps({"r": list(reading), "v": base64.b64encode(vector.tobytes()).decode("ascii")}, ensure_ascii=False) + "\n"

    def _open(self, path, flags):
        self.path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        return os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | flags, 0o600), "w", encoding="utf-8")

    def _rewrite(self):
        part = self.path.with_name(self.path.name + ".part")
        with self._open(part, os.O_TRUNC) as out:
            out.writelines(self._line(r, v) for r, vectors in self.heard.items() for v in vectors)
        os.replace(part, self.path)

    def add(self, reading, vector):
        import numpy as np

        vector = np.asarray(vector, dtype=np.float32)
        self._put(reading, vector)
        with self._open(self.path, os.O_APPEND) as out:
            out.write(self._line(reading, vector))

    def remembered(self, reading):
        return len(self.heard.get(reading, ()))

    def similarity(self, reading, vector):
        """Mean of the closest earlier cuts of this reading, or None when it was never confirmed."""
        vectors = self.heard.get(reading)
        if not vectors:
            return None
        import numpy as np

        return float(np.sort(np.stack(vectors) @ vector)[-fork_memory.TOP:].mean())


def lanes_of(request):
    """[(engine, tokens)] from `[[engine, text], ...]`, without the lanes that have no words."""
    lanes = [(str(engine), fork_experiment.tokens(str(text))) for engine, text in request.get("lanes", [])]
    return [(engine, words) for engine, words in lanes if words]


def spots_of(lanes):
    base, spots = fork_experiment.forks(lanes, ())
    return base, [s for s in spots if len(s["readings"]) >= 2]


def place(words_of, base, spot, reading):
    """Where a reading of a fork stands: {engine, start, len} in the text of the first engine that wrote it, counted in letters and digits
    (so punctuation and spaces do not move it)."""
    engine = spot["readings"][reading][0]
    words = words_of[engine]
    lo, hi, _ = fork_experiment.boundaries(base, words)
    a, b = spot["span"]
    start, end = lo[a], hi[b]
    return {"engine": engine, "start": sum(map(len, words[:start])), "len": sum(map(len, words[start:end]))}


def votes(lanes, vectors, base, spots, memory, margin=MARGIN):
    """(votes, detail). A vote is the place of the reading the sound is sure about at a fork. The detail has every reading of every fork
    that could be cut, with its similarity (absent when never confirmed) and how many cuts are remembered: numbers to re-run the decision
    with another margin or weight, no text."""
    words_of = dict(lanes)
    out, detail = [], []
    for spot, vector in zip(spots, vectors):
        if vector is None:
            continue
        readings = []
        for reading in spot["readings"]:
            entry = place(words_of, base, spot, reading)
            similarity = memory.similarity(reading, vector)
            entry["remembered"] = memory.remembered(reading)
            if similarity is not None:
                entry["similarity"] = round(similarity, 6)
            readings.append(entry)
        detail.append(readings)
        ranked = sorted((r for r in readings if "similarity" in r), key=lambda r: -r["similarity"])
        if len(ranked) >= 2 and ranked[0]["similarity"] - ranked[1]["similarity"] >= margin:
            out.append({k: ranked[0][k] for k in ("engine", "start", "len")})
    return out, detail


class Service:
    def __init__(self, acoustic, memory, margin=MARGIN):
        self.acoustic, self.memory, self.margin = acoustic, memory, margin
        self.encoded = collections.OrderedDict()
        self.lock = threading.Lock()  # one model, one user: requests run one after another

    def encode(self, key, pcm):
        import torch

        samples = torch.frombuffer(bytearray(pcm[: len(pcm) // 2 * 2]), dtype=torch.int16).float() / 32768.0
        self.encoded[key] = self.acoustic.encode(samples.numpy().tobytes())
        while len(self.encoded) > ENCODED:
            self.encoded.popitem(last=False)

    def cut(self, key, base, spots):
        return fork_memory.cut(self.acoustic, self.encoded[key], base, [s["span"] for s in spots])

    def handle(self, request, pcm=b""):
        with self.lock:
            op, key = request.get("op"), str(request.get("key", ""))
            if op == "encode":
                self.encode(key, pcm)
                return {"ok": True}
            if key not in self.encoded:
                return {"ok": False, "error": "unknown key"}
            lanes = lanes_of(request)
            if len({tuple(words) for _, words in lanes}) < 2:
                return {"ok": True, "votes": [], "detail": []}
            base, spots = spots_of(lanes)
            if op == "vote":
                found, detail = votes(lanes, self.cut(key, base, spots), base, spots, self.memory, self.margin)
                return {"ok": True, "votes": found, "detail": detail}
            if op == "learn":
                return {"ok": True, "learned": self.learn(key, lanes, fork_experiment.tokens(request.get("text", "")))}
            return {"ok": False, "error": "unknown op"}

    def learn(self, key, lanes, final):
        base, spots = fork_experiment.forks(lanes, final)
        spots = [s for s in spots if len(s["readings"]) >= 2 and s["truth"] in s["readings"]]
        learned = 0
        for spot, vector in zip(spots, self.cut(key, base, spots)):
            if vector is not None:
                self.memory.add(spot["truth"], vector)
                learned += 1
        return learned


class Handler(socketserver.StreamRequestHandler):
    timeout = 10

    def handle(self):
        started = time.monotonic()
        op = "?"
        try:
            request = json.loads(self.rfile.readline(MAX_HEADER))
            op = request.get("op")
            pcm = b""
            if op == "encode":
                size = int(request["bytes"])
                if not 0 < size <= MAX_AUDIO:
                    raise ValueError("audio size")
                pcm = self.rfile.read(size)
                if len(pcm) != size:
                    raise ValueError("audio cut short")
            reply = self.server.service.handle(request, pcm)
        except Exception as error:  # only the kind of error: its message can quote the input
            print("voiceprint: %s failed: %s" % (op if op in ("encode", "vote", "learn") else "request", type(error).__name__), flush=True)
            reply = {"ok": False, "error": type(error).__name__}
        print("voiceprint: %s took %d ms" % (op if op in ("encode", "vote", "learn") else "request", (time.monotonic() - started) * 1000), flush=True)
        try:
            self.wfile.write((json.dumps(reply) + "\n").encode())
        except OSError:
            pass  # the Gateway stopped waiting


class Server(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    daemon_threads = True

    def __init__(self, path, service):
        path = Path(path)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.unlink(missing_ok=True)
        old = os.umask(0o177)
        try:
            super().__init__(str(path), Handler)
        finally:
            os.umask(old)
        self.service = service


def bootstrap(service, events_dirs, audio_dirs):
    """Learns from every confirmed utterance that still has its audio, oldest first."""
    found, _ = fork_experiment.utterances(events_dirs, audio_dirs)
    learned = failed = 0
    for utterance in found:
        try:
            service.encoded["bootstrap"] = service.acoustic.encode(service.acoustic.read(utterance["audio"]))
            learned += service.learn("bootstrap", utterance["lanes"], utterance["final"])
        except Exception:  # one unreadable recording does not stop the rest
            failed += 1
    return {"utterances": len(found), "learned": learned, "failed": failed}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("command", choices=["serve", "bootstrap"])
    parser.add_argument("--model", required=True, help="directory (or Hugging Face id) of SenseVoiceSmall in funasr form")
    parser.add_argument("--memory", required=True)
    parser.add_argument("--socket")
    parser.add_argument("--threads", type=int, default=8)
    parser.add_argument("--margin", type=float, default=MARGIN)
    parser.add_argument("--events-dir", action="append")
    parser.add_argument("--audio-dir", action="append")
    args = parser.parse_args(argv)

    import torch

    torch.set_num_threads(args.threads)
    service = Service(fork_experiment.Acoustic(args.model), Memory(args.memory), args.margin)
    if args.command == "bootstrap":
        if not args.events_dir or not args.audio_dir:
            parser.error("bootstrap needs --events-dir and --audio-dir")
        print(json.dumps(bootstrap(service, args.events_dir, args.audio_dir)))
        return
    if not args.socket:
        parser.error("serve needs --socket")
    with Server(args.socket, service) as server:
        print("voiceprint: ready, %d readings remembered" % len(service.memory.heard), flush=True)
        server.serve_forever()


if __name__ == "__main__":
    main()
