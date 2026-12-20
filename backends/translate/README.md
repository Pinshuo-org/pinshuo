# Translation container (backends/translate)

The container behind voice translation (decision 0066, plan `docs/plans/0066-voice-translation.md` step 4). `llama-server` (llama.cpp, CPU build) runs a GGUF translation model, Hy-MT3-1.8B at `Q4_K_M`; a small Rust adapter in front of it serves the completion contract `pinshuo.postprocess.v1` (`protocol/postprocess/`) on a Unix socket.

- **External:** `PostprocessService` on `unix:/run/pinshuo/translate.sock`: `GetCapabilities` (label `pinshuo.dev/kind: postprocess`, features `translation` and `resource-usage`), `GetHealth`, `Complete(instruction, text, deadline_ms)`.
- **Internal:** `llama-server` on `127.0.0.1:18080` inside the container, started by the adapter, one slot (`-np 1`), web page off, its own log off (`--log-disable`: prompts are the person's text). The adapter talks plain HTTP to it (`src/http.rs`, a 120-line client with no TLS: the image holds no `libssl`).
- **No network.** The container runs with `--network none`; the socket in the shared run directory is all it needs.
- **The model is not in the image** and not in the installer: the model directory is mounted read-only at `/models` (default file `Hy-MT3-1.8B-Q4_K_M.gguf`, about 1.3 GB, Apache-2.0; licences in `docs/compliance/translation-models.md`). With no file the container runs and the health check reports a missing dependency (a restart would not supply it; `pinshuo-healthcheck` counts that as healthy, as for the other backends).

## What `Complete` does

| Request | Answer |
| --- | --- |
| The instruction is `Flow::translate`'s ("Translate the text into …"), the text is 1 to 400 characters, the deadline is 100 ms to 10 s (0 means 2 s), the model is loaded and free within the deadline | `DONE` with the translation, `elapsed_ms` |
| Any other instruction, an empty or too long text, a deadline outside the range, the model not loaded or still loading, the single slot busy for the whole deadline | `REFUSED` at once (no text) |
| The deadline passes while the model works | gRPC `DEADLINE_EXCEEDED`. The connection to `llama-server` is closed, which stops the generation |
| `llama-server` answers an error, something that is not JSON, or an empty text | gRPC `INTERNAL` (the Gateway counts it as failed and commits the source text) |

The prompt is one user message: the instruction, a blank line, the text. Greedy decoding (`temperature` 0, `top_k` 1), no prompt cache, the answer limited to twice the characters plus 64 tokens (at most 512). This is what `tools/translate-eval` measured: zh to en 810 / 1016 ms, en to zh 669 / 720 ms (median / 95th percentile, 4 threads; `docs/research/voice-translation.md`).

**Logs hold no text.** An outcome line has the outcome, the number of characters and milliseconds, nothing else (`tests/binary.rs` runs the program, sends sentinel text down every path that logs and checks the log).

## Image

`Containerfile`: llama.cpp is pinned to tag `b13549` (the commit `3b72f5d`, which the latency was measured with; the build stops if the tag points elsewhere). CPU only, `LLAMA_OPENSSL=OFF`, `GGML_CPU_ALL_VARIANTS` with dynamic backends, so the image runs on any x86-64 and picks AVX2 or AVX-512 at start. The runtime stage is `FROM scratch` with a minimal Fedora root (`libstdc++`, `libgomp`), the adapter, `pinshuo-init` as entry point and `pinshuo-healthcheck`; no shell. A build step fails if `libssl` or `libcrypto` is in the image. The MIT licence texts of llama.cpp and its bundled libraries are in `/usr/share/licenses/llama.cpp/`.

```bash
bash deploy/pinshuo.sh build translate        # or: podman build -f backends/translate/Containerfile -t pinshuo-backend-translate:local .
PINSHUO_TRANSLATE=1 bash deploy/pinshuo.sh up # or: podman compose --profile translate up
bash deploy/pinshuo.sh probe translate        # pinshuo-probe --profile postprocess
```

Gateway side (`deploy/gateway.example.toml`): `voice_translate = true` and `voice_translate_service = "unix:/run/pinshuo/translate.sock"`. The container is not a `[[backend]]`, and discovery skips its socket.

## Tests

- `cargo test -p pinshuo-backend-translate` (in CI): the adapter against a fake `llama-server` that answers, answers in chunks, stalls, sends garbage, sends nothing, sends an error, is loading, or is slow (`tests/service.rs`); the program itself (`tests/binary.rs`); the HTTP client and the request rules in unit tests.
- `cargo test -p pinshuo-probe --test postprocess` and `cargo test -p pinshuo-healthcheck --test postprocess`: the probe profile and the health-check mode against the real adapter service.
- The real model, on the local machine only (needs about 1.3 GB and a CPU): build the image, then `bash deploy/pinshuo.sh probe translate` against the running container. Results are in the plan.
