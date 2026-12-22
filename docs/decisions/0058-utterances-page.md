# 0058 Utterances page: the records center lists retained utterances with their text and plays the audio

Status: Accepted (2026-12-19). Follows ADR 0056 (retained audio) and 0057 (tools). It makes an exception to ADR 0050's rule that the records API gives counts and never text; the body of 0050 is not changed.

> Update 2026-12-22: The LAN proxy address is now `pinshuo.n.hagicode.com`; `pinshuo.n.pro` was removed. The text below names the address used at the time.

## Context

ADR 0056 stores each released utterance as a small Opus file and puts its `utterance_id` in the decision event. Until now the only ways to look at it were `pinshuo voice-audio list` and a generated report; neither lists the text next to the sound or plays it. The web page (records center, ADR 0050) is where the user looks at their records, so that is where a list and a player belong.

The records API so far gave counts only. The utterances page needs text and sound, so it is the exception. The project is built to be self-hosted: the owner decides who can reach the service and how much to protect it, so the page carries no network or privacy restriction of its own.

## Decision

1. **Off unless asked.** The records center takes `--audio-dir` (the audio store, mounted read-only). Without it `GET /api/utterances` answers `{"enabled":false}` and the audio route answers 404. `deploy/pinshuo.sh` mounts `$PINSHUO_AUDIO_DIR` (default `<history>/audio`) at `/var/lib/pinshuo-audio:ro` and passes the flag only when that directory exists, so machines that never turned retention on are unchanged.
2. **No address restriction.** The routes answer on every address the records center is reachable at, including the LAN proxy (`pinshuo.n.pro`); there is no host check and no extra consent step. Who can reach the service, and whether it needs authentication, is up to how the owner hosts it (the same as for the rest of the page). Turning on retention (ADR 0056) and mounting the store are the owner's switches.
3. **Routes.**
   - `GET /api/utterances?limit=20&offset=0` (limit 1 to 200): newest first; per utterance the time, the final text, each engine's own text and answer time, which engines the choice came from, how the choice was made, key hold and wait, whether it was undone or re-chosen, the miss kind and reasons for a `speech_miss`, and the file's size and duration (from the Ogg headers) or `null` when the file is gone. Also `total`, `with_audio`, `audio_bytes`.
   - `GET /api/utterances/{id}/audio`: the Opus file as `audio/ogg`, with `Range` so the browser can seek. `Cache-Control: no-store`, `nosniff`.
4. **Narrow by construction.** The module `src/utterances.rs` reads the event files itself and shares nothing with `Dataset`, so no statistics route can pick up text through it. The id must match the exact shape the Gateway writes (`yyyymmddThhmmssZ-` and 8 lowercase hex digits) before it is turned into a path `<dir>/<day>/<id>.opus`; a symbolic link in the store is not followed (this keeps the file route from being used to read other files). The directory is opened read-only (no write, no delete); clearing stays with `pinshuo voice-audio clear`.
5. **Page.** Menu entry "Utterances" (`#/utterances`). Each row shows the time, the length, the choice mode, the final text, a native `<audio controls preload="none">` (nothing is fetched until play) and, folded, what each engine heard with the chosen one marked. Starting one player pauses the others. 20 rows a page. Texts in English and Chinese.

## Not done

- **No delete or download button.** Deleting is `pinshuo voice-audio clear`; copying out is `pinshuo voice-audio export`.
- **No acoustic figures on the page** (level, noise, pauses). They are in `tools/pinshuo-voice-analysis` (ADR 0057) and are not computed in the service.
- **No authentication was added**, as with the rest of the page.

## Verification

- `cargo test -p pinshuo-records`: id shape and traversal, symbolic links, joining events with files, corrections and duplicates, a request with the proxy's host name works, byte ranges, disabled without `--audio-dir`.
- `cd records/web && pnpm test && pnpm build`: list rendering, the single player at a time, the failure, disabled and empty states.
- On this machine: image rebuilt, container restarted with the audio mount; `curl` with `Host: 127.0.0.1` and with `Host: pinshuo.n.pro` both list the retained utterances and serve their audio.
