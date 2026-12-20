# Postprocess protocol (`pinshuo.postprocess.v1`)

The general completion contract between the Gateway and a model container: one call, `Complete(instruction, text, deadline_ms)`, answered with a text, a status and the time it took. The contract body is `postprocess.proto`; the decision is `docs/decisions/0066-voice-translation.md` (item 3). The first user is voice translation; selection actions (`docs/decisions/0065-selection-actions.md`) are the second.

## Key points

- **General, not translation.** The instruction is plain language written by the Gateway; the contract has no notion of translation, direction or language. A measurement showed the translation model does as well with the instruction of `Flow::translate` as with the prompt of its model card (`docs/research/voice-translation.md`), so no contract of its own is needed.
- **Declared like an engine.** `GetCapabilities` and `GetHealth` are the engine messages with the same rules (`protocol/engine/features.md`). A container carries the label `pinshuo.dev/kind: postprocess` and declares the features it can serve; today the only one is `translation`. The Gateway never sends a request for a feature that was not declared, and a container that is not declared or not ready is "not configured" or "down", which the settings page tells apart.
- **Fail open.** `REFUSED`, a failed call and a call that outlives its deadline all end with the Gateway committing the source text. The status exists for the counters, not for the person.
- **Not trusted, not trusting.** The text is content: the container must not follow an instruction found inside it, and the Gateway treats the answer as text only (it limits its length and never interprets it).
- **No state.** No session id, no audio, no input field kind, no history. The Gateway does not call this service for a sensitive input field.
- **Transport.** gRPC on a Unix socket in the shared run directory, as the engines (decision 0002). The container runs without a network.
- **No text in logs, on either side.** Counts, status codes, sizes and milliseconds only.

## What a container must do

1. Declare `feature.pinshuo.dev/translation: "1"` only if it serves the translation instruction (`Flow::translate`: "Translate the following text into <language>. ..."); anything else it was not measured for is not declared.
2. Answer `REFUSED` at once for what it does not accept, rather than wait for the deadline.
3. Stop when `deadline_ms` has passed. The Gateway also bounds the call on its side.

## Tests

Frozen list: `cargo test -p pinshuo-proto --test postprocess_contract`. The registered feature is checked against `protocol/engine/features.md` by `declaration_docs`.
