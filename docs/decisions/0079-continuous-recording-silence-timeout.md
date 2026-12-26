# 0079 Continuous recording ends after a silence timeout, shown as a countdown

Status: Accepted (2026-12-26). From the owner's request. Changes item 4 of ADR 0078; the rest of 0078 stands.

## Context

ADR 0078 lets only the user end a continuous recording. A forgotten one keeps the microphone open for as long as the session lasts and sends whatever is said to every selected engine.

## Decision

1. **Silence ends it.** The countdown starts at the tap, runs while nobody speaks and starts over when somebody does. When it runs out the recording ends exactly like a tap: what was said is recognised and committed, then the voice suffix.
2. **The setting `voice-idle-timeout`** is the length in seconds: `off`, `10`, `15`, `30` (default), `60`, `120` or `300`. It is read when a recording is switched on. `off` gives the behaviour of 0078.
3. **The frontend counts.** `DictationController` already knows from `SpeechDictation.hearing` whether somebody is speaking; the Gateway and its contract are unchanged. No countdown runs while the recording is paused for a sensitive field.
4. **The panel shows it.** `VoicePanel.idle_left_ms` and `idle_total_ms` tell the helper what is left; it counts down by itself. A ring around the dot runs down; in the last 10 seconds (or the last third of a shorter timeout) it turns amber, beats once a second, and the label counts the seconds. With reduced motion the ring moves in whole seconds.

## Consequences

- Silence starts after the Gateway's pause detector, about one second after the last word, so the recording ends that much later than the timeout.
- A noisy room that holds the detector open also keeps the countdown from running (see 0078).
- Without the UI helper the countdown is not drawn; the recording still ends on time.

## Alternatives

- **Counting in the Gateway.** It would need the setting passed in the press and the remaining time pushed back; the frontend has everything it needs already.
