# 0082 The retention store says when something is being recorded

Status: Accepted (2026-12-27). From the owner's request. Adds to ADR 0056; the rest of 0056 stands.

## Context

A tool that reads the retention store (the speaking coach) learns about an utterance only when its `.opus` file appears, which is after the person has finished speaking. It cannot show that it has noticed anything while they are still talking.

## Decision

1. **A marker file.** While an utterance is being recorded, the store holds an empty `<dir>/<yyyy-mm-dd>/<id>.recording`, mode 0600. It has no audio and no text; the name carries the time the recording started.
2. **Only with retention.** It is written when retention is configured and its switch on the settings page is on. A sensitive field refuses voice before capture starts, so it is never marked.
3. **Push to talk.** The marker is made when capture starts, before the press reaches the engine, and carries the utterance's id. It is removed after `<id>.opus` has been written, or at once when nothing will be written: cancelled, failed, too short, or all encoders busy.
4. **Continuous dictation** (ADR 0078) captures all the time, so the marker follows the sentences: made when a sentence starts, removed at the pause that ends it. Its id is its own, and the sentence's audio is stored under another.
5. **Never in the way of input.** Creating it is two directory creations and one empty file. A store that cannot be written leaves the recording unmarked and otherwise unchanged.
6. **Crashes.** Pruning deletes `.recording` files older than an hour, as it does `.part` files. A reader must also ignore markers older than the longest recording it expects.

## Consequences

- A reader of the store can tell, within its own polling delay, that the person is speaking. Whoever can read the store can see that too.
- Readers must keep ignoring files other than `*.opus`; the command line, the records page and the voice analysis tool already do.
- With a dictation, there is a short gap between the marker going and the sentence's audio appearing, longer when the engines are still busy with the sentence before.

## Alternatives

- **A "speech started" event from the export service** (ADR 0049). The reader would need the export listener and a collector, for one bit that the store it already reads can carry.
