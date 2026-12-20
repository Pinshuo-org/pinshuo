"""Minimal client for the pinyin part of pinshuo.engine.v1 over a unix socket.

The Python stubs are generated at run time from protocol/engine/engine.proto into a temporary directory,
so nothing generated is committed. Needs `grpcio` and `grpcio-tools` (see README.md for the uv command line).

Privacy: this module never prints pinyin, preedit or candidate text. Callers decide what to write, and the
eval script writes detailed case records only to a directory the user chooses.
"""

from __future__ import annotations

import importlib
import sys
import tempfile
import time
import uuid
from dataclasses import dataclass, field
from pathlib import Path

VK_APOSTROPHE = 0xDE  # VK_OEM_7 on US keyboards; the backend maps it to "'" (keymap.rs)
PINYIN_CODE = {1: "UNHANDLED", 2: "COMPOSING", 3: "CANCELLED", 4: "COMMITTED"}

_stub_cache: dict[str, object] = {}


def load_stubs(repo_root: Path):
    """Generate and import engine_pb2 and engine_pb2_grpc from protocol/engine/engine.proto."""
    if "pb2" in _stub_cache:
        return _stub_cache["pb2"], _stub_cache["grpc"]
    from grpc_tools import protoc  # provided by grpcio-tools
    import grpc_tools

    proto_dir = repo_root / "protocol" / "engine"
    out_dir = Path(tempfile.mkdtemp(prefix="pinshuo-engine-stubs-"))
    include_well_known = Path(grpc_tools.__file__).parent / "_proto"
    args = [
        "grpc_tools.protoc",
        f"-I{proto_dir}",
        f"-I{include_well_known}",
        f"--python_out={out_dir}",
        f"--grpc_python_out={out_dir}",
        str(proto_dir / "engine.proto"),
    ]
    rc = protoc.main(args)
    if rc != 0:
        raise RuntimeError(f"protoc failed with exit code {rc}")
    sys.path.insert(0, str(out_dir))
    pb2 = importlib.import_module("engine_pb2")
    grpc_mod = importlib.import_module("engine_pb2_grpc")
    _stub_cache["pb2"], _stub_cache["grpc"] = pb2, grpc_mod
    return pb2, grpc_mod


@dataclass
class Outcome:
    """One pinyin reply, plus the wall-clock time of the call."""

    code: str
    commit_text: str
    preedit: str
    cursor: int
    texts: list[str]
    consumed_lens: list[int]
    elapsed_ms: float
    error: str = ""
    error_code: int = 0
    raw_key: int = 0
    notes: list[str] = field(default_factory=list)


class Engine:
    def __init__(self, repo_root: Path, socket_path: str, timeout_s: float = 10.0) -> None:
        import grpc

        self.pb2, grpc_mod = load_stubs(repo_root)
        # The C-core client would put the percent-encoded socket path into :authority, which the tonic
        # server resets (PROTOCOL_ERROR). A plain authority is what curl sends and works.
        self.channel = grpc.insecure_channel(
            f"unix:{socket_path}", options=[("grpc.default_authority", "localhost")]
        )
        self.stub = grpc_mod.EngineServiceStub(self.channel)
        self.timeout_s = timeout_s

    def close(self) -> None:
        self.channel.close()

    def capabilities(self):
        return self.stub.GetCapabilities(self.pb2.GetCapabilitiesRequest(), timeout=self.timeout_s)

    def health(self):
        return self.stub.GetHealth(self.pb2.GetHealthRequest(), timeout=self.timeout_s)

    def new_session(self) -> str:
        return uuid.uuid4().hex

    def _outcome(self, response, started: float) -> tuple[Outcome, int]:
        elapsed = (time.perf_counter() - started) * 1000.0
        if response.WhichOneof("outcome") == "error":
            err = response.error
            return Outcome("ERROR", "", "", 0, [], [], elapsed, error=err.message, error_code=err.code), 0
        res = response.result
        cands = res.candidates if res.HasField("candidates") else None
        out = Outcome(
            code=PINYIN_CODE.get(res.code, str(res.code)),
            commit_text=res.commit_text,
            preedit=res.preedit,
            cursor=res.cursor,
            texts=list(cands.texts) if cands else [],
            consumed_lens=list(cands.consumed_lens) if cands else [],
            elapsed_ms=elapsed,
        )
        return out, (cands.snapshot if cands else 0)

    def key(self, session: str, vk: int, shift: bool = False, page_size: int = 5) -> tuple[Outcome, int]:
        """Send one key; returns the outcome and the candidate snapshot number (0 when there are none)."""
        req = self.pb2.PinyinKeyRequest(
            session_id=session,
            key=self.pb2.KeyEvent(virtual_key=vk, modifiers=self.pb2.Modifiers(shift=shift)),
            candidate_page_size=page_size,
        )
        started = time.perf_counter()
        response = self.stub.PinyinKey(req, timeout=self.timeout_s)
        out, snapshot = self._outcome(response, started)
        return out, snapshot

    def type_text(self, session: str, keys: str) -> Outcome:
        """Send letters (and "'" for the apostrophe key) one by one; returns the last outcome."""
        last = None
        for ch in keys:
            vk = VK_APOSTROPHE if ch == "'" else ord(ch.upper())
            last, _ = self.key(session, vk)
        assert last is not None
        return last

    def select(self, session: str, snapshot: int, index: int) -> Outcome:
        req = self.pb2.PinyinSelectRequest(session_id=session, snapshot=snapshot, index=index, select_key=self.pb2.SELECT_KEY_DIGIT)
        started = time.perf_counter()
        response = self.stub.PinyinSelect(req, timeout=self.timeout_s)
        out, _ = self._outcome(response, started)
        return out

    def reset(self, session: str) -> None:
        self.stub.PinyinReset(self.pb2.PinyinResetRequest(session_id=session), timeout=self.timeout_s)

