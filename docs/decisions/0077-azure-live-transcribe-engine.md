# 0077 A second Azure speech engine, `azurelive`: `gpt-live-transcribe` over the realtime WebSocket, with its own configuration, one reused connection and the vocabulary as keywords

Status: Accepted (2026-12-25). From the owner's request to use `gpt-live-transcribe` from Azure for voice input. Adds a speech engine in the sense of ADR 0007; the engine protocol and the Gateway are unchanged.

## Context

The `azure` engine uses the Azure Speech SDK with `AZURE_SPEECH_KEY` and `AZURE_SPEECH_REGION`. `gpt-live-transcribe` is not reachable that way: it is a model deployed on a Microsoft Foundry (Azure OpenAI) resource and spoken to over `wss://<resource>.openai.azure.com/openai/v1/realtime?intent=transcription`, with the deployment name in the session configuration. Its input is 24 kHz PCM16; the Gateway and the recorders produce 16 kHz. It takes language hints and a list of keywords, and has no server voice detection, so the client commits the input buffer when the key is released.

The Azure catalogue lists a request quota of 10 per minute for this deployment. Measured on 2026-12-25, 25 utterances on one connection within 43 seconds and 20 new connections within 8 seconds were all accepted, so the figure does not count commits or connections as observed. Under a bulk replay the service processed about three seconds of audio per second in total, whatever the number of connections.

## Decision

1. **A separate engine, not a model setting of `azure`.** Id `azurelive` (no hyphen: the deploy script builds variable names from engine ids). Both can run at once.
2. **Its own configuration**, `~/.config/azure-live-transcribe/credentials.env`: `AZURE_OPENAI_ENDPOINT`, `AZURE_OPENAI_API_KEY`, `AZURE_OPENAI_DEPLOYMENT`. It is mounted read-only into the container, as the other key directory is.
3. **Only recognition is new.** `azurelive_service.py` takes the session protocol, the recorders and the vocabulary reading from `azure_service.py`; `backends/asr` is unchanged.
4. **One connection, reused.** It is opened when the service starts, kept after each utterance and replaced after 50 minutes. If it breaks during an utterance, the whole utterance is sent again on a new one, once. A refusal (rate limit, rejected key) is not retried and fails the utterance as `rate_limited` or `credentials_rejected`.
5. **The vocabulary goes as `keywords`**, at most 1000 words, leaving out words the service would reject (`<`, `>`, line breaks).
6. **Speech priority 31**, just after `azure`. It takes part only where the speech engine preference includes it.

## Consequences

- Audio is uploaded to Azure. A Global Standard deployment may process it in any region where the model is deployed. It is billed by audio duration.
- One more image, `pinshuo-backend-asr-azurelive`. It is not in the CI image matrix or `.release/images.conf`, so it is built locally (`bash deploy/pinshuo.sh build asr-azurelive`) and not published.
- In the Compose file the service is behind the `azurelive` profile, because most installations have no such deployment.

## Verification

- `python3 -B azurelive/test_azurelive.py` (from `backends/asr/services`): fake WebSocket, no network.
- The container started on the test machine, registered with the Gateway, took the pushed vocabulary, transcribed a synthesized sentence and passed `bash deploy/pinshuo.sh probe azurelive`.
