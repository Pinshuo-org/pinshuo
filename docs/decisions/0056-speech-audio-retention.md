# 0056 Speech audio retention: the Gateway keeps each released utterance as a small Opus file on this machine, tied to its decision event by an `utterance_id`

Status: Accepted (2026-12-19). Supplements ADR 0045 (the "audio is kept only in memory, never written to disk" rule now has one opt-in exception) and ADR 0049 (the "not in the events: audio" rule is kept; events only carry an id). The bodies of both are not changed. The `pinshuo` command for the store and the analysis tool, listed below as not done, are in ADR 0057.

## Context

Pinyin and speech input already leave a text record (ADR 0049, 0053, 0054): what each engine heard, what the person chose, how long they held the key. Later features want the other half, the voice itself:

- **Speech quality evaluation:** noise, level, speaking rate, pauses, how far the engines agree on this person's audio.
- **Spoken-language coaching:** compare what was said (each engine's own text) with what the person finally committed, and listen again for the parts that were misheard.

Both need the audio of a past utterance. The Gateway is the only place that has it in a uniform form: since ADR 0045 it captures the microphone itself (16 kHz s16le mono) for engines that declare `audio-input`, keeps one buffer per speech segment, and throws it away when the segment ends.

Two things could go wrong. The export buffer (ADR 0049) is 5000 events and 16 MiB in memory, and one minute of raw audio is 1.9 MB, so audio in the event stream would push the text events out. And a voice is more sensitive than text: the "turn `export_listen` on and you consent" rule of ADR 0049 does not cover it.

The owner's requirement is that the stored form be as small as practical, so that keeping history does not cost much disk.

## Decision

1. **Separate store, separate switch.** Audio never goes through the export buffer or `ExportService`. A new setting, `[gateway] speech_audio_retain_dir`, turns retention on; not written, empty or `"off"` means nothing is kept, and the behaviour is exactly as before. Writing it is the user's consent to keep their own voice on this machine. It is independent of `export_listen`.
2. **What is kept.** The audio the Gateway captured for an utterance, from the press to the release, taken once the key is released and capture has finished. Utterances shorter than 0.3 seconds (an accidental tap) are not kept. A press that is cancelled before the release never reaches this point and keeps nothing. An utterance cancelled or rejected after the release is kept, and its `SpeechMiss` or decision names the file.
3. **Encoding: Opus, speech mode, 8 kbit/s, 60 ms frames, through an external encoder.** The default command is
   `opusenc --quiet --speech --bitrate 8 --framesize 60 --raw --raw-rate 16000 --raw-chan 1 --raw-bits 16 - {output}`.
   Measured on a 15-second Mandarin synthetic sentence: 6 kbit/s 12.8 KB, **8 kbit/s 16.2 KB**, 10 kbit/s 20.3 KB, 12 kbit/s 23.6 KB, 16 kbit/s 29.7 KB, against 493.6 KB raw. So **about 1 KB per second of speech, 63 KB per minute, roughly 30 times smaller than raw PCM**; a hundred five-second utterances a day are about 0.5 MB. 6 kbit/s is audibly rough and would hurt pronunciation work, so 8 is the floor we ship. Voice is wideband (16 kHz) at this rate. The command is a setting (`speech_audio_retain_command`, must contain `{output}`), so a different bitrate or another encoder is a config change, not a code change.
   Why an external encoder: the Gateway image is a minimal root (glibc and libgcc, plus `parec` for capture, ADR 0045). A bundled libopus would add a C build to the workspace, the vendored packaging (RPM, DEB, no network) and the Windows build. Installing the `opus-tools` package in the image is the same kind of cost as `pulseaudio-utils`.
4. **Layout.** `<dir>/<yyyy-mm-dd>/<utterance_id>.opus` (UTC date). Directories 0700, files 0600. A file appears only complete: it is written as `<id>.opus.part` and renamed. `utterance_id` is `<yyyymmdd>T<hhmmss>Z-<8 hex>`, made when capture starts.
5. **Linking to events.** `SpeechDecision.utterance_id = 8` and `SpeechMiss.utterance_id = 5`, both optional strings, added at the end (no reused field numbers; the frozen-list test is updated). The id is non-empty only when retention is on and the Gateway captured this utterance. A non-empty id says retention was attempted, not that the file exists: the encoder can fail, or the store can be pruned. Text, timing and selection stay in the events; the downstream joins them to the audio by this id. A reopened choice and its `Correction` use the same id, since they are about the same utterance. The collector writes `utterance_id` into the JSON line only when it is set.
6. **Never in the way of input.** On release the Gateway copies the buffer and spawns a task; encoding is out of the release path. At most 2 encoders run at once; when both are busy the audio is dropped, not queued. An encoder that fails, times out (30 s) or writes an empty file leaves nothing behind. The log has one line with the category of the failure and never audio or recognized text.
7. **Bounded disk.** After each stored file the store is pruned: files older than `speech_audio_retain_days` (default 30, 1 to 3650) are deleted, then the oldest files until the total is at most `speech_audio_retain_max_mb` (default 256 MiB, 1 to 1048576). Pruning looks only at `<dir>/<yyyy-mm-dd>/*.opus` and `*.opus.part`, so pointing the setting at a wrong directory cannot delete other files. At 8 kbit/s, 256 MiB is about 70 hours of speech.
8. **Deployment.** The Gateway image carries `opusenc` and only the libraries it links (libopusenc, libopus, libFLAC, libogg), copied from an `opus-tools` install in the image's build stage. Installing the `opus-tools` package into the image as is pulls opusfile, libcurl and OpenSSL for tools that are never run, which measured +33 MB (27.6 to 60.5 MB); copying just `opusenc` keeps the image at 27.7 MB. The build fails if `opusenc` cannot run from the final root. The suggested directory in `gateway.toml` is `/var/lib/pinshuo/history/audio`, inside the history directory that is already mounted, so there is no new mount. It ships commented out (off). To clear the history, delete the directory.
9. **Scope.** Only audio the Gateway captured, that is, engines that declare `audio-input`. An engine without it reads the microphone itself and the Gateway never has that audio (see "Not done").

## Not done

- **Engines that do not declare `audio-input` are not covered.** The commercial adapters in `pinshuo-ime-adapters` have an `--audio-input` switch (off by default, ADR 0045); an engine that has it turned on is covered, an engine that reads the microphone itself is not. Making the Gateway capture for retention alone (without any `audio-input` engine) would start a second reader on the microphone; it is a separate decision.
- **No `pinshuo` command for the store yet** (list, export, clear). Deleting the directory clears it.
- **No analysis service.** Quality evaluation and coaching are separate, later work that reads the store and the JSONL events. `records/` does not read audio.
- **Utterances longer than `speech_audio_max_secs` (default 60) lose their beginning**, because the in-memory buffer drops the oldest audio; the stored file is what the buffer still held.
- **Which utterance is kept is not filtered by the person's choice** (only `HUMAN_CONFIRM` segments, for example). Everything released is kept; the label in the event says how trustworthy the text is.

## Consequences

- With the setting off nothing changes: no encoder is started and no id is generated into events.
- With it on, the user's voice is stored on disk in the clear (the files are 0600, the directory 0700; there is no encryption at rest). Anyone with access to the account can listen. The setting comment and the ADR say so.
- The Gateway image grows by about 1 MB (`opusenc` and four libraries).
- `SpeechTiming` gains `utterance_id`, and `SegmentAudio` gains the retention state; no other component changes. The client and engine protocols do not change.

## Verification

- `cargo test -p pinshuo-gateway --lib retain config audio`: ids and dates, stored complete and private, a short tap skipped, a failing or missing encoder leaving nothing, busy encoders dropping, pruning by age and size and only inside the store layout, the real default encoder (skipped where `opusenc` is missing) giving an Ogg Opus file under a tenth of the raw size, config defaults and validation.
- `cargo test -p pinshuo-gateway --test client_audio retention`: a released utterance is stored once and its decision event carries the same id; without the setting nothing is stored and the event has no id.
- Image (2026-12-19): the encode command run inside the built image, as the container user with a mounted output directory, gives a byte-identical 16224-byte file for the same input as on the host; a throwaway Gateway container with retention on starts and listens (config accepted); `parec` is still in the image.
- `cargo test -p pinshuo-proto --test ingest_contract` (frozen list with the two new fields) and `cargo test -p pinshuo-collector`.
