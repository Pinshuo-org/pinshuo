# 0077 A second Azure speech engine, `azurelive`: `gpt-live-transcribe` over the realtime WebSocket, with its own configuration, one reused connection and the vocabulary as keywords

Status: Accepted (2026-12-25). From the owner's request to use `gpt-live-transcribe` from Azure for voice input. Adds a speech engine in the sense of ADR 0007; the engine protocol and the Gateway are unchanged.

## Context

The `azure` engine uses the Azure Speech SDK with `AZURE_SPEECH_KEY` and `AZURE_SPEECH_REGION`. `gpt-live-transcribe` is not reachable that way: it is a model deployed on a Microsoft Foundry (Azure OpenAI) resource and spoken to over `wss://<resource>.openai.azure.com/openai/v1/realtime?intent=transcription`, with the deployment name in the session configuration. Its input is 24 kHz PCM16; the Gateway and the recorders produce 16 kHz. It takes language hints and a list of keywords, and has no server voice detection, so the client commits the input buffer when the key is released.

The deployment reports a limit of 10 requests per minute. Measured on 2026-12-25, 25 utterances on one connection within 43 seconds and 20 new connections within 8 seconds were all accepted, so the figure does not count commits or connections as observed.

## Decision

1. **A separate engine, not a model setting of `azure`.** Id `azurelive` (no hyphen: the deploy script builds variable names from engine ids). Both can run at once.
2. **Its own configuration**, `~/.config/azure-live-transcribe/credentials.env`: `AZURE_OPENAI_ENDPOINT`, `AZURE_OPENAI_API_KEY`, `AZURE_OPENAI_DEPLOYMENT`. It is mounted read-only into the container, as the other key directory is.
3. **Only recognition is new.** `azurelive_service.py` takes the session protocol, the recorders and the vocabulary reading from `azure_service.py`; `backends/asr` is unchanged.
4. **The audio is resampled to 24 kHz by a 16-tap windowed sinc**, in the service, with no added dependency. Linear interpolation was tried first: on 20 utterances it recalled 67% of the English words against 81% for ffmpeg's resampler, with the same audio and settings.
5. **One connection, reused.** It is opened when the service starts, kept after each utterance and replaced after 50 minutes. If it breaks during an utterance, the whole utterance is sent again on a new one, once. A refusal (rate limit, rejected key) is not retried and fails the utterance as `rate_limited` or `credentials_rejected`.
6. **The vocabulary goes as `keywords`**, at most 1000 words, leaving out words the service would reject (`<`, `>`, line breaks).
7. **Speech priority 31**, just after `azure`. It takes part only where the speech engine preference includes it.

## Consequences

- Audio is uploaded to Azure. A Global Standard deployment may process it in any region where the model is deployed. It is billed by audio duration.
- One more image, `pinshuo-backend-asr-azurelive`. It is not in the CI image matrix or `.release/images.conf`, so it is built locally (`bash deploy/pinshuo.sh build asr-azurelive`) and not published.
- In the Compose file the service is behind the `azurelive` profile, because most installations have no such deployment.

## Verification

- `python3 -B azurelive/test_azurelive.py` (from `backends/asr/services`): fake WebSocket, no network.
- The container started on the test machine, registered with the Gateway, took the pushed vocabulary, transcribed a synthesized sentence and passed `bash deploy/pinshuo.sh probe azurelive`.

## Measurements (2026-12-25)

Token error is the edit distance over Chinese characters, English words and numbers, ignoring punctuation.

**Synthesized speech with known text**, 45 clips from `tools/vocab-corpus` (edge-tts voices, sentences built around hotwords), as is and after the 8 kbit/s Opus encoding that retained audio goes through. 4 of the 270 runs ended in an error and count as empty text.

| Engine | Token error, clean / Opus | Hotword found, clean / Opus |
| --- | --- | --- |
| `azurelive` with keywords | 7.5% / 9.7% | 69% / 65% |
| `azurelive` without keywords | 11.6% / 12.3% | 56% / 48% |
| `sensevoice` | 9.5% / 10.1% | 48% / 40% |

**Retained utterances** (ADR 0056), 186 whose stored audio is complete (SenseVoice reads about as much from it as it did live). The reference is the text committed at the time, which is mostly one of the older engines' output, so it favours them.

| Engine and audio | Token error | English words recalled |
| --- | --- | --- |
| `azurelive`, retained (Opus) | 16.9% | 57% |
| `sensevoice`, retained (Opus) | 12.0% | 34% |
| `sensevoice`, original | 6.3% | 48% |
| `doubao`, original | 11.2% | 91% |
| `sogou`, original | 5.6% | 71% |

On these recordings `azurelive` recalls more English words than SenseVoice on the same audio and makes more errors overall. The difference is largest on utterances under 5 seconds. Silence before and after the audio and `delay: xhigh` did not clearly change that. Because compression hurts this model more than SenseVoice, a fair comparison with the other engines needs live use with original audio.

**Latency**, 12 retained utterances sent one at a time at real-time speed: release to final text 1.1 s median (0.4 to 3.0 s), first draft about 2.2 s after speech starts. No run of these measurements was refused for rate.

**Upload bandwidth decides the latency.** The session sends base64 PCM, about 64 KB/s of upload while speaking, and audio that cannot be sent in time delays the result. With the test machine's uplink busy with other traffic, six alternating runs each of one 9 s sentence gave release to final text of 3.2 to 12.2 s with `audio/pcm` and 0.4 to 0.7 s with `audio/pcmu` (G.711, a sixth of the size). G.711 misread the end of that sentence in 4 of 6 runs and PCM in none, so it is not used; its accuracy has not been evaluated. The bulk replay's ceiling of about three seconds of audio per second is consistent with the same limit.

