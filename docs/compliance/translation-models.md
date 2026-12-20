# Licence check for the translation models and runtime

Candidates for the voice translation hook (ADR 0066, measurement in `docs/research/voice-translation.md`). **Nothing here is shipped in an image or the repository.** The model is a file the user downloads and the container mounts at runtime, the way the Wanxiang data and the recognition models are handled; this file records what to check before a release that does ship or fetch it.

Checked on 2026-12-20 against the Hugging Face model cards and licence files, the `llama.cpp` repository and the Python package metadata. Only the licence of the weights as published was read; the licences of the training data were not. Re-check before release.

| Item | Role | Licence | Evidence | Where it sits in Pinshuo | Notes |
| --- | --- | --- | --- | --- | --- |
| Hy-MT3-1.8B (and the GGUF conversions `Hy-MT3-1.8B-Q4_K_M.gguf`, `Q8_0`) | The model ADR 0066 proposes | Apache-2.0 | Card `license: apache-2.0`; `LICENSE.txt` begins "Tencent Hy-MT3 is licensed under Apache-2.0 ... does not impose any additional restrictions beyond those specified in the license" | Downloaded by the user with a CLI command, mounted into the translation container; not in the image | Apache-2.0 asks for the licence text and the notices to travel with any copy that is redistributed. A download command that fetches from the publisher's repository and writes `LICENSE.txt` next to the file, like `PINSHUO-DATA-NOTICE.txt` for the Wanxiang data (ADR 0055), meets that without redistributing. Pin the file by SHA-256 |
| Hy-MT2-1.8B | The earlier generation | Apache-2.0 | Card and `LICENSE.txt` | Not used | The Hy-MT2 card itself recommends Hy-MT3 |
| `llama.cpp` (`llama-server`, `libggml`, `libllama`) | Runs the GGUF model on CPU | MIT | `LICENSE` ("Copyright (c) 2023-2026 The ggml authors"); `licenses/` holds notices for bundled parts (`LICENSE-jsonhpp`, `LICENSE-shaderc`) | Built into the translation container image | Ship the MIT text and the bundled notices. The default build links OpenSSL (`libssl`, `libcrypto` showed up in `ldd`); build without it (the server does not need TLS on a local socket), as the Gateway image keeps its dependencies to `glibc` and `libgcc` (AGENTS.md). Which `licenses/` entries end up in the binary was not checked |
| Opus-MT `opus-mt-zh-en` | Measured as the small baseline | CC-BY-4.0 | Card `license: cc-by-4.0` | Not proposed | Attribution required (author, licence, a link, a note of changes: the CTranslate2 conversion and int8 quantization are changes). Allowed commercially |
| Opus-MT `opus-mt-en-zh` | Same | Apache-2.0 | Card `license: apache-2.0` | Not proposed | The two directions have different licences on their cards; if this baseline is ever shipped, list each one |
| CTranslate2 | Runs Opus-MT | MIT | Python package metadata | Not proposed | |
| NLLB-200 distilled 600M | A common multilingual baseline | **CC-BY-NC-4.0** | Card `license: cc-by-nc-4.0` | **Excluded** | Non-commercial. Pinshuo is distributed through public package repositories and releases; do not use it, and do not use it to produce text for the tests that are published |
| Qwen2.5 Instruct (0.5B, 1.5B), M2M100-418M | General or multilingual models | Apache-2.0; MIT | Card `license` fields | Not measured, not proposed | Listed so the next person need not look them up. A general instruct model was not tested against a model made for translation |

## What to check before a release that fetches the model

- The download URL, file name and SHA-256 are pinned; the download command (a `pinshuo` CLI subcommand; the model is not in the installer, ADR 0066 item 11) verifies the digest before use, as `deploy/pinshuo-install.sh` does for the Wanxiang files.
- `LICENSE.txt` of the model and the `llama.cpp` MIT text are installed next to the model or in the image, and `PINSHUO-DATA-NOTICE.txt` (or a sibling) names the model and says it is downloaded from the publisher, not redistributed.
- The model card for the exact revision is read again: a later revision can change the licence.
- If Pinshuo ever hosts a copy of the weights itself (a mirror, a bundled installer), it becomes a redistribution and the Apache-2.0 notice duties apply to Pinshuo's copy. Not planned.
- The output of the model is the person's own text. Neither card read here restricts it. Not legal advice, and not checked against the full text of Apache-2.0 beyond the notice duties above.

## Not checked

- Training-data licences and any claim by the publisher about them.
- Whether Hy-MT3's published weights are the same as the GGUF conversions (the GGUF repository carries the same `LICENSE.txt`; the conversion was done by the publisher, per its own card).
- Patent and export rules of any jurisdiction beyond what Apache-2.0 says.
