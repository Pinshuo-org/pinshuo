# Fake backend (`pinshuo-backend-fake`)

Implements `EngineService` from `protocol/engine/engine.proto`. Both pinyin and speech are deterministic fake engines
with injectable latency, failures and disconnects. Used by Gateway, probe tools, container end-to-end tests and fcitx5 tests.

It does not connect to a real input method and does no recognition. All results are determined by a fixed lexicon and the configuration; the same input always gives the same output.

## Build and test

```bash
cd repos/pinshuo
cargo test -p pinshuo-backend-fake --test contract   # contract tests (gate)
cargo build -p pinshuo-backend-fake --bins           # command-line binary
```

The contract tests call the real service through an in-process gRPC client, over both loopback TCP and Unix socket transports,
and also run the binary through its command line.

## Library API

```rust
use pinshuo_backend_fake::{start, FakeConfig, Faults, ListenAddr};

let mut config = FakeConfig::default();          // pinyin and speech both declared, health ready
config.faults = Faults {
    delay: std::time::Duration::from_millis(30), // wait 30 ms before each RPC
    ..Faults::default()
};
let server = start("tcp:127.0.0.1:0".parse::<ListenAddr>()?, config).await?;
let actual = server.addr().clone();              // with port 0, the system-assigned port
server.shutdown().await?;                        // shut down and wait; the Unix socket file is deleted
```

- `start` only starts the service on the current tokio runtime and returns a `FakeServer`. Dropping the handle requests shutdown.
- `wait_closed` waits for the service to end on its own, for example when a fault-injected disconnect time arrives.
- `start` returns an error right away if the configuration is invalid (no capabilities, empty final text, invalid listen address, Unix socket path already exists).

## Command line

```bash
pinshuo-backend-fake --listen unix:/run/pinshuo/fake.sock
pinshuo-backend-fake --listen tcp:127.0.0.1:50051 --capability speech --delay-ms 20
```

| Option | Meaning | Default |
| --- | --- | --- |
| `--listen ADDR` | Required. `unix:/absolute/path` or `tcp:127.0.0.1:port` (loopback addresses only) | none |
| `--engine-id ID` | Engine identifier | `fake` |
| `--capability CAP` | `pinyin` or `speech`, comma-separated or repeated | both declared |
| `--health STATE` | `ready`, `degraded` or `unavailable` | `ready` |
| `--health-detail TEXT` | Short health status description | empty |
| `--delay-ms MS` | Fixed delay for each RPC | 0 |
| `--fail-after-calls N` | Calls after the Nth call return gRPC `UNAVAILABLE` | never fails |
| `--engine-unavailable` | Session RPCs return `ENGINE_UNAVAILABLE`; health reports unavailable | off |
| `--disconnect-after-ms MS` | Close the listener and all connections this long after startup | never disconnects |
| `--speech-final-text TEXT` | Final text returned after release (fixed) | `你好` |
| `--speech-no-speech` | No speech: return `no_speech` directly after release | off |
| `--speech-pending-polls N` | Number of polls that return pending before and after release | 1 |
| `--speech-draft-count N` | Number of drafts returned after the pending polls | 2 |

Exit codes: `0` normal end (Ctrl-C, or disconnected as configured); `2` invalid arguments or values, not started; `1` startup or run failure.
Invalid values are reported as errors. They are never silently replaced with defaults or another transport.

## Listen addresses

- `unix:/path`: the path must be absolute, its parent directory must exist, and the path itself must not exist.
  The socket file is deleted on shutdown. An existing path is never overwritten.
- `tcp:127.0.0.1:port`: only loopback addresses are accepted. Port 0 is assigned by the system.

## Capabilities and exclusivity

- The capability declaration includes the selected capabilities (`feature.pinshuo.dev/pinyin`, `feature.pinshuo.dev/speech`). When both are declared, `feature.pinshuo.dev/exclusive` is declared too. `--speech-level`, `--vocabulary` and candidate depth map to `speech-level`, `vocabulary` and `candidate-depth`. The label `pinshuo.dev/kind` is `fake`, and `protocol.major` is 1.
- Pinyin and speech share one engine: only one pinyin composition or one speech session at a time.
  Conflicts return protocol business error codes (`ENGINE_HELD_BY_PINYIN`, `ENGINE_HELD_BY_SPEECH`,
  `SESSION_SPEECH_IN_PROGRESS`), not gRPC transport errors.
- Calling an undeclared capability returns gRPC `UNIMPLEMENTED`.

## Pinyin

The fixed lexicon is in `src/lexicon.rs`. `shi` has 14 candidates, which tests paging at 5 per page. Multi-syllable entries such as `nihao`, and prefix entries such as `ni`, make partial commits testable.

Keys (Windows virtual key codes):

| Key | Result |
| --- | --- |
| Letters `A`–`Z` (`0x41`–`0x5A`) | Append a lowercase letter to the composition, regenerate candidates, return `COMPOSING` |
| Backspace `0x08` | Delete the last letter; when the composition is empty it ends, returns `CANCELLED` |
| Esc `0x1B` | Clear the composition, return `CANCELLED`, commit no text |
| Space `0x20`, digits `0x31`–`0x39`, PgUp `0x21`, PgDn `0x22` | During a composition return `UNHANDLED`: selection goes through `PinyinSelect`, paging is done by Gateway |
| Other keys, or keys with Ctrl, Alt or Meta | `UNHANDLED` |

Conventions (Gateway must follow them):

- The candidates are the full list (`CandidateList.texts`), and `page_size` defaults to 5. The engine does not track pages, so the first candidate of the second page has index 5.
- Selection uses `PinyinSelect`: `snapshot` is the snapshot of the most recent candidates, `index` is the index into the full list, and `select_key` says whether it was space or a digit.
  An expired snapshot returns `STALE_SNAPSHOT`; an out-of-range index returns `INVALID_CANDIDATE`.
- Partial commit: `code` is `COMMITTED`, `commit_text` is the committed text, and `preedit` is the remaining pinyin.
  Candidates are regenerated from the remaining pinyin and come with a new snapshot. After the whole text is committed, `preedit` is empty and there are no candidates.
- `PinyinReset` clears the session's composition and invalidates its snapshot. Other sessions' compositions are not affected.
- The candidate page size must be 0 (default 5) to 9; other values return `INVALID_REQUEST`. A key code outside 1 to 254 returns `INVALID_KEY`.

## Speech

A press-and-hold state machine:

1. `SpeechPress`: start recording. The same session's pinyin composition is cleared; pinyin compositions in other sessions return `ENGINE_HELD_BY_PINYIN`.
2. `SpeechPoll` (while recording): returns `pending`.
3. `SpeechRelease`: release, and start waiting for recognition.
4. `SpeechPoll` (after release): first returns `pending` `pending_polls` times; then returns `draft_count` drafts,
   each a longer prefix of the final text; then returns `final`, which can be returned repeatedly.
5. `SpeechAck`: only allowed after `final` (otherwise `FINAL_NOT_READY`). After the ack the session ends and the engine is released.

Other cases:

- `no_speech` (`--speech-no-speech`): returns `no_speech` directly after pending. The session ends after that poll and no ack is needed.
- `SpeechCancel`: can be called at any time; it discards drafts and results and releases the engine. If the session does not exist it returns `UNKNOWN_SESSION`.
- A request that does not belong to the session always returns `UNKNOWN_SESSION`.

Recognized text is not written to logs. The engine does not log; the debug output of `SpeechConfig` shows only the character count, not the text.

## Health

- `--health ready`: `READY`, reason `NONE`.
- `--health degraded`: `DEGRADED`, reason `SLOW_RESPONSE`.
- `--health unavailable`: `UNAVAILABLE`, reason `FAILED`.
- With `--engine-unavailable`, health also reports `UNAVAILABLE` (reason `FAILED`), consistent with the session RPCs.
- The detail text comes from `--health-detail` and contains no recognized text.

## Fault injection

| Injection | Behavior | Test |
| --- | --- | --- |
| Fixed delay | Each RPC waits `delay` before processing; the measured latency is at least the injected value | `fixed_delay_is_applied_to_every_rpc` |
| Fail after N calls | Counting covers **all** RPCs, starting at 1. Calls 1 to N succeed; every later call returns gRPC `UNAVAILABLE` | `failure_after_n_calls_returns_unavailable_from_call_n_plus_one` |
| Engine unavailable | Session RPCs return the business error `ENGINE_UNAVAILABLE`; capability declaration and health check can still be called | `engine_unavailable_is_a_business_error_and_health_reports_unavailable` |
| Disconnect after startup | After the configured time, close the listener and all connections; new connections then fail | `service_disconnects_after_configured_time` |

The library API sets these through the `Faults` struct, and the command line sets them through the options above; the two are equivalent.

## Layout

- `src/config.rs`: configuration struct and validation.
- `src/engine.rs`: state machines for pinyin compositions and speech sessions (synchronous and deterministic, no I/O).
- `src/lexicon.rs`: fixed lexicon and candidate generation.
- `src/service.rs`: gRPC service layer and the fault-injection point.
- `src/server.rs`: listen addresses, startup, shutdown and disconnect.
- `src/main.rs`: command line.
- `tests/contract.rs`: contract tests.
