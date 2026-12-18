# 0033 Batch keys: `more_keys`, for evaluation and stress testing

Status: Accepted (2026-12-13). Supplements ADR 0002 and ADR 0023 (feature declaration).

## Context

The pinyin fusion evaluation (`gateway/examples/pinyin_eval.rs`) has to capture each engine's answer to a large number of inputs. One input is about 21 letters, and the protocol takes only one key per call, so each input needs 21 round trips.
Commercial IME backends drive the input method through Wine or fcitx bridging. Each keystroke on that bridge waits a fixed quiet window (15 to 20 ms) before it reads candidates. Measured single-key times are 15 to 38 ms (see `experiments/fusion-eval/results/latency.md` in `Pinshuo.Docs`), so a whole input takes several hundred milliseconds to one or two seconds. The bridge protocol itself already supports sending several keys and waiting once (`KEYS`); it is the gRPC layer that limits this.

## Decision

1. **Add an optional field `repeated KeyEvent more_keys = 4` to `PinyinKeyRequest`.** The `key` is sent first, then each of `more_keys` in turn, and candidates are read and returned only once, after the last key. There is no new rpc, because every backend would then need a stub for a new rpc; a new field costs nothing for backends that do not declare it.
2. **Gated by the feature `feature.pinshuo.dev/key-batch` (revision 1), which requires declaring `pinyin`.** A backend that does not declare it does not recognise the field and would process only `key`, silently dropping the other keys. So callers must read the declaration before deciding whether they can use it. `protocol.minor` goes up by one (2).
3. **Only the letters A to Z and the apostrophe (0xDE) are allowed, with no modifier keys.** Other keys (backspace, enter, paging, the digits used for selection) would commit early or change state, and intermediate results are not returned, so the semantics would be unclear. When one is encountered, the call returns `INVALID_KEY` and the whole batch is not sent.
4. **The result should be the same as the last result of key-by-key calls.** Backend implementations must be verified against key-by-key (same preedit, same first-page candidates). Because an input method's candidates may arrive asynchronously (cloud candidates), a batch read may be earlier or later than key-by-key. So the evaluation treats "whether batch and key-by-key agree" as a check and reports the proportion that disagrees.
5. **The Gateway does not use it.** Online users press one key at a time, so batching has no meaning there. It is only for the evaluation tool `pinyin_eval collect --batch`.

## Consequences

- Given up: a new rpc (it would require changing every implementation); allowing other keys inside a batch (unclear semantics).
- Costs: each backend that wants the speed-up must implement it, and batch/key-by-key consistency must be verified rather than assumed.
- The speed-up in collection helps only evaluation; online latency is unchanged. To reduce single-key latency online, the bridge's quiet window must change or completion must be judged from events.

## Measurements (2026-12-13, first 100 corpus entries, key-by-key and batch each run once)

| Backend | Preedit agrees | First choice agrees | Top 5 on first page agree | Average time (key-by-key → batch) | Conclusion |
| --- | --- | --- | --- | --- | --- |
| qqpinyin | 100% | 100% | 100% | 463 → 80 ms | Declared |
| sogou | 100% | 100% | 100% | 954 → 564 ms | Declared (cloud candidates still wait after the quiet window, so the speed-up is limited) |
| xunfei | 100% | 100% | 100% | 611 → 78 ms | Declared |
| baidu | 98% | 92% | 92% | 397 → 59 ms | **Not declared** |

Baidu control: the same input typed key by key twice gives 97% first-choice agreement with itself. Batch against key-by-key differs by 8%, and the extra disagreement is not timing noise but path dependence: key by key, the IME recomputes on every keystroke, carrying the state of the previous step (sometimes it even drops the first letter, e.g. `ianzai`), while the batch computes only once at the end. Neither is "correct", but the batch collects something other than the result of real key-by-key input, which violates item 4 above. So baidu does not declare `key-batch`, and in the evaluation baidu is still collected key by key.
This also shows that the verification in item 4 cannot be skipped: a backend with a large speed-up must pass the control first.

Not implemented: doubao (already 8.6 ms per key, not needed), local engines (0.7 to 9 ms per key, not needed), wetype (data not reliable, not verified).
