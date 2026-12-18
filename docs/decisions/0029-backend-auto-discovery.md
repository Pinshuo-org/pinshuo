# 0029 Automatic backend registration: scan the socket directory and generate the engine lists from declarations and priorities

Status: Accepted (2026-12-10). Partly superseded by ADR 0035: the "scans only once at startup" consequence below no longer holds (see ADR 0035). Supplements ADR 0009 (multi-pinyin backends), ADR 0007 (multi-engine speech), and ADR 0023 (engine declarations); does not overturn them.

## Context

Capabilities were already discovered automatically: the Gateway connects to a backend, reads its `GetCapabilities`, and what the backend declares is what it can do (ADR 0023). But "which backends exist" and "which backends take part" were still entirely hand-written: each backend needs a `[[backend]]` section, and multi-engine setups must also list ids in order in `speech_engines` and `pinyin_engines`. Adding a new backend container meant editing the configuration; forgetting `pinyin_engines` when two backends both declared pinyin caused an error at startup.

## Decision

1. **New `gateway.discover`: an absolute directory path.** If it is not set, discovery is off and behaviour is exactly as before. If it is set, the Gateway scans the directory for `<id>.sock` at startup (it must be a socket, the id must be valid, and it must not be the socket the Gateway itself listens on) before doing anything else. A backend's address is that socket, and the file name is the backend id.
2. **Probing:** for each new candidate, connect, read the declaration once, and disconnect (`gateway.discover_timeout_ms`, default 2000; connecting and reading the declaration each count against it).
   - A socket that does not answer (connection refused, timeout) is skipped, with the reason recorded, and not registered.
   - A socket that answers is registered even if the protocol is incompatible (the tray shows `协议不兼容`, "protocol incompatible", which is easier to diagnose than pretending it does not exist). A declaration with neither pinyin nor speech is skipped.
3. **`[[backend]]` is still writable; for the same id, the hand-written entry wins** (to change the timeout, the hosting mode, or the address), and that socket is then not registered. With automatic registration on, writing no `[[backend]]` at all is also valid.
4. **Engine lists are generated automatically, and the configuration can override them.** When `speech_engines` and `pinyin_engines` are not written, they are taken from all protocol-compatible backends that declare that capability (including the hand-registered ones), ordered by priority. Where a list is written, the written list wins; a list that is not written is still generated as usual. The order keeps its original meaning: the first pinyin entry anchors the preferred choice, and the first speech entry is the preferred engine that is selected automatically when the countdown ends.
5. **Priority is declared in the backend's declaration:** the parameters `param.pinshuo.dev/pinyin-priority` and `param.pinshuo.dev/speech-priority`, integers from 0 to 10000. Lower is more preferred; if not written, 100 is used; ties are broken alphabetically by id. They are per capability, because the pinyin and speech positions of the same backend are not necessarily the same. An invalid value is simply ignored (the general rule for readers), and `validate()` gives a warning. This is a parameter, not a feature: `engine.proto` does not change, `protocol.minor` does not change, and an older Gateway treats it as an unknown key and ignores it. It is registered under "registered parameters" in `protocol/engine/features.md`.
6. **Expansion happens at the start of `Gateway::start` and produces a fully written static configuration.** Later registration, routing, and status calculation do not know about this. `Gateway::config()` returns the expanded configuration, `Gateway::discovery()` returns what was done (who was registered, who was skipped and why, and which lists were generated), and `pinshuo-gateway` writes it to standard error at startup. Checks of backend ids referenced in the configuration happen in two passes: when automatic registration is on, the first pass does not check references, and they are checked after expansion.

## Positions of each backend

Lower numbers come first, with gaps of 10 to leave room for new backends. Both Doubao entries are first. Pinyin keeps the order that was hand-written in `deploy/gateway.toml`. Speech is ordered "online recognition first, local models after": Doubao, Sogou, azure, and Xunfei (all of which do cloud recognition) come first; sensevoice, funasr, and qwen (local models) come later. This differs from the original hand-written order.

| Backend | Pinyin | Speech | Where it is written |
| --- | --- | --- | --- |
| doubao | 10 | 10 | The backend's own declaration |
| wanxiang | 20 | | The backend's own declaration (`--pinyin-priority`, default 20) |
| rime-frost | 22 | | An instance of the wanxiang backend (ADR 0031), start parameter `--pinyin-priority 22` |
| rime-ice | 24 | | Same, `--pinyin-priority 24` |
| qingjian | 26 | | `backends/qingjian` (ADR 0031), `--pinyin-priority`, default 26 |
| libime | 28 | | `backends/libime` (ADR 0031), `--pinyin-priority`, default 28 |
| xunfei | 40 | 40 | The backend's own declaration |
| qwen | | 70 | Start parameter `--speech-priority`, supplied by `deploy/pinshuo.sh` |
| funasr | | 60 | Same as above |
| sensevoice | | 50 | Same as above |
| azure | | 30 | Same as above |
| sogou | 30 | 20 | The backend's own declaration |
| qqpinyin | 50 | | The backend's own declaration |
| baidu | 60 | | The backend's own declaration |
| wetype | 70 | | The backend's own declaration |

The speech adapter (`backends/asr`) runs four engines in one program with different positions, so its positions are given by start parameters. Every other backend is a separate program, and its position is written as a constant next to its declaration.

## Consequences

- Adding a backend means starting a container and putting its socket in the same directory; no Gateway configuration changes. The backend declares its own priority; adjusting positions means changing the backend, not the Gateway.
- **Scanning happens only once, at startup.** A socket that appears after startup is registered only after the Gateway is restarted, and so is a backend that did not answer at startup (the automatically generated lists contain only those that answered at that time). This is a deliberate limit: the registration table, routing scope, and engine lists are all fixed after startup; changing backends at runtime would mean changing all of them, which is left for later. Hand-written `[[backend]]` entries with hand-written lists are not affected: they reconnect continuously, so a late backend recovers.
- Startup can wait up to one probe timeout more (probes run concurrently, not one after another).
- Only Unix sockets are scanned. TCP backends have nothing to scan; they continue to be written by hand as `[[backend]]`.
- The existing `deploy/gateway.toml` is not changed and still registers explicitly. To switch to automatic registration, add `discover = "/run/pinshuo"`, delete the `[[backend]]` entries that need no overrides, and delete the two lists. (The 2000 ms request timeout that Doubao and Xunfei need must keep their `[[backend]]` entries, or the backends must report it themselves; this phase did not do that.) Priorities come from each backend's declaration.
