# pinshuo-probe

Backend checker. Connects to a pinyin or voice backend and checks, against its own declarations, whether the declarations and behavior conform to the engine protocol
([`protocol/engine/`](../../protocol/engine/README.md) and [`features.md`](../../protocol/engine/features.md))。
No Gateway or microphone is needed. Run it on a new backend, or after upgrading one, before anything else.

```sh
cargo run -p pinshuo-probe -- unix:/run/pinshuo/wanxiang.sock
cargo run -p pinshuo-probe -- tcp:127.0.0.1:50051 --profile pinyin --strict
cargo run -p pinshuo-probe -- tcp:127.0.0.1:50051 --format json \
  --require feature.pinshuo.dev/candidate-depth=1 --expect-candidate nihao=你好
```

## Run against all backends in the deployment

`bash deploy/pinshuo.sh probe [backend id ...] [-- probe options]`: reads the backends registered as `[[backend]]` in the Gateway configuration, maps the container's `/run/pinshuo/*.sock` to the host's `PINSHUO_RUN_DIR`,
and checks each one; sockets that do not exist are skipped. The expected features are passed according to the backend type (a backend that declares both pinyin and speech and makes them mutually exclusive: pinyin, speech, `exclusive`; wanxiang: pinyin;
sensevoice, funasr, qwen: speech; azure: speech and vocabulary). The speech checks press and release the record key, and a real engine opens the microphone briefly, so run it when no one is using the input method.
Exit codes: 0 all passed, 1 failures, 2 invalid arguments. Options for the checker go after `--`, e.g. `-- --strict --format json`.

## What it checks

Checks are expanded from the capabilities the backend declares: what it declares is checked, and what it does not declare is only checked for "no misuse". Each check has a stable ID.

| ID | Level | Content |
| --- | --- | --- |
| D1 to D4 | MUST, SHOULD | `GetCapabilities` replies; the protocol major version matches; the declaration conforms to the spec (key-value syntax, revision numbers, feature dependencies); nothing suspicious (reserved-domain spelling, missing `engine_version`) |
| D5, D6 | MUST | The capabilities required by `--profile` are declared |
| D7 | MUST | Each `--require` item: the declaration has this annotation or label (if a value is given, it must also match) |
| D8, D9 | SHOULD | When the vocabulary or read depth is not declared, the matching RPC returns `UNIMPLEMENTED` |
| H1, H2 | MUST, SHOULD | `GetHealth` returns a valid state; the reason is `NONE` when ready. If the backend is unavailable, the behavior checks after it are skipped (P0) |
| H3 | SHOULD | If `resource-usage` is declared: `GetHealth` carries `resources`, and the reading time and memory are both non-zero |
| P1 to P11 | MUST, SHOULD | Pinyin: empty `session_id`, out-of-range key, composition, pre-edit, candidate table structure, page size, out-of-range index, stale snapshot, selection up to commit, reset |
| P12, P13 | MUST | Read depth (checked only if declared): snapshot number unchanged, candidate table only appended at the end, unknown snapshot returns `STALE_SNAPSHOT` |
| P14 | SHOULD | Content: after typing the pinyin, the candidates include the expected word (default `nihao` → `你好`; add more with `--expect-candidate`) |
| S1 to S12 | MUST, SHOULD | Speech state machine: press, level, acknowledging before release, release, polling until final or no_speech, acknowledgement, cancel, vocabulary |
| S13, S14 | MUST, SHOULD | Audio input (decision 0045): if `audio-input` is declared, push a short stretch of silence (open, chunk, end) and the stream reports no error; if not declared, `SpeechAudio` should be UNIMPLEMENTED |
| X1 to X3 | MUST, SHOULD | Pinyin and speech both declared: if `exclusive` is declared, check `ENGINE_HELD_BY_*` and `SESSION_SPEECH_IN_PROGRESS`; if not, check that the two can coexist |

Levels: an unmet MUST is recorded as a failure; an unmet SHOULD is recorded as a warning, and counts as a failure with `--strict`. The content check (P14) is SHOULD, because different engines naturally produce different candidates.

Speech checks only the protocol and state machine; no audio is fed in. With no voice input, a real engine may stay pending after release; this is a warning from S6 (lengthen it with `--speech-timeout-ms`),
not a failure. Real recognition quality needs a smoke test at the microphone; it is not covered here.

## Options

| Option | Meaning |
| --- | --- |
| `ADDR` | `unix:/absolute/path` or `tcp:host:port` |
| `--profile` | `auto` (default, by declaration), `declaration` (declarations and health only), `pinyin`, `speech`, `full` (the last three require the backend to declare the matching capabilities) |
| `--require KEY[=VALUE]` | An annotation or label that must be in the declaration; repeatable. Used to assert "we expect it to have these features" |
| `--expect-candidate PINYIN=TEXT` | Content check; repeatable |
| `--strict` | Treat warnings as failures |
| `--format text\|json` | Output format. Each check in json has `id`, `requirement`, `status`, `title`, `detail` |
| `--timeout-ms`, `--speech-timeout-ms` | Limits for a single RPC and for waiting on speech |
| `--speech-hold-ms` | How long to hold after pressing speech before release; default 400. A real engine needs over a hundred milliseconds to open the microphone; holding too briefly records no audio and returns `ENGINE_UNAVAILABLE` |
| `--show-text` | Include the plain text of candidates and committed text in the output |

Exit codes: 0 no failures; 1 failures (with `--strict`, warnings count too); 2 invalid arguments or the backend cannot be reached.

## Privacy

Recognized text and pinyin input content must not be written to logs (the protocol's privacy rule). By default the checker prints only counts, not candidates, committed text, recognized text or expected words.
To see plain text, `--show-text` must be given explicitly.

## Tests

`cargo test -p pinshuo-probe` runs against an in-process fake backend (compliant) and a few deliberately non-compliant stubs (different major version, invalid declaration, declared but not implemented),
asserting the specific result of each check and that the default output contains no text content.

Backends that need a real engine are used only on the local machine: once it is running, run this program against its listen address; it is not run in CI.
