# 0070 — One id per recognition (`utterance_id`)

Status: Accepted (2026-12-20)

## Context

`SpeechPress`, `SpeechPoll` and the other voice calls only carry `session_id`, the id of the frontend session. It is the same for every recognition in that session, so a backend cannot tell which recognition a result belongs to.

A cloud engine can answer late. When the person interrupts a recognition (for example by choosing another engine's text on the choice card) the Gateway cancels that lane, but the cloud request is still running. Its result arrives after the next press and is taken for the new recognition. Doubao showed this most often: the adapter could only compare an engine press number that the engine writes when the result appears, not when the recognition started.

## Decision

- `SpeechPressRequest.utterance_id` (field 2, optional): a GUID the Gateway makes for every press. It names this one recognition from its first moment.
- `SpeechPollResult.utterance_id` (field 5, optional): the backend echoes the id it was given at press.
- Feature `utterance-id` (revision 1, requires `speech`; `ENGINE_PROTOCOL_MINOR` 4 to 5): a backend declares it when it keeps the id for the whole segment and echoes it in every poll result.
- The Gateway always sends the id. It checks the echo only when it is not empty: an echo that differs from the id sent means the result belongs to another recognition. The Gateway does not use that result; the lane is treated as failed and cancelled, so the engine is released, and the segment goes on with the other lanes (a single-engine segment ends with an error and the person can try again). An empty echo (an old backend) is accepted as before.
- The id is not written to logs together with text. It is a different thing from the retained-audio id of decision 0056 (a timestamp plus random digits, the audio file name, carried by the decision events): that one stays as it is.

## Backends

A backend that can carry the id to its engine just echoes it. A backend whose engine cannot (Doubao: a closed input method behind `bridge.exe`) binds the id to the engine's own session number at the start of the press and drops any result with another session number (see the Doubao README in `pinshuo-ime-adapters`).

## Consequences

- The protocol change is additive: old backends ignore field 2 and never write field 5; an old Gateway ignores field 5.
- Adapters in `pinshuo-ime-adapters` raise the `rev` of the four pinshuo dependencies to a commit that has this change.
