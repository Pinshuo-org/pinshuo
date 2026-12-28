# tinyasr speech backend (experimental)

Speech-only backend over [tinyasr](https://github.com/dkaraush/tinyasr) with the Chinese model (also for mixed Chinese and English). The Gateway's hotwords and terms bias recognition. Why and how well it works: [decision 0084](../../docs/decisions/0084-tinyasr-experimental-backend.md).

## Parts

| Path | What | License |
| --- | --- | --- |
| `src/` | `pinshuo-tinyasr-decode`, the decoder process (hotwords and PCM on stdin, text on stdout) | GPL-3.0-or-later |
| `patches/` | Changes to tinyasr for hotwords | GPL-3.0-or-later |
| `TINYASR_REF`, `scripts/fetch-tinyasr.sh` | Pinned upstream commit, checked out to `backends/tinyasr-src` (ignored) | |
| `Containerfile` | Adapter backend, recognition service and decoder in one image, for local use | the image contains GPL code |
| `../asr/services/tinyasr/` | The recognition service | Apache-2.0 |

## Run it

In the repository root:

```sh
backends/tinyasr/scripts/fetch-tinyasr.sh --models   # models to ~/.local/share/pinshuo/tinyasr-models
bash deploy/pinshuo.sh build asr-tinyasr
PINSHUO_AUDIO_INPUT=1 bash deploy/pinshuo.sh restart-asr tinyasr   # leave out the variable if the other engines record themselves
```

The Gateway registers it within a few seconds, and it appears among the recognition engines in the settings panel. Switch it on there to compare it with the others.

Stop it: `podman rm -f pinshuo-asr-tinyasr`.

`bash deploy/pinshuo.sh probe tinyasr` ends by clearing the engine's vocabulary; run `restart-asr tinyasr` afterwards so the Gateway pushes it again.

## Tests

```sh
python3 -I -m unittest discover -s backends/asr/services/tinyasr   # the service, with a stand-in decoder
cd backends/tinyasr && ./scripts/fetch-tinyasr.sh && cargo build --release
```
