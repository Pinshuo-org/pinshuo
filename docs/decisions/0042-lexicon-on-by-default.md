# 0042 The personal pinyin lexicon is on by default: with two or more pinyin backends it learns and generates the lexicon file automatically

Status: Accepted (2026-12-15). Changes only the default switch of ADR 0037; the learning rules, privacy boundary, and command line are unchanged.

## Context

ADR 0037 set `[gateway] lexicon` to `false` by default, on the grounds that the lexicon writes the words the user chose to a local file. But the lexicon only acts on the multi-pinyin-backend fusion path: with just one pinyin backend it does not learn, inject words, or change candidates. Getting "it gets better the more you use it" required the user to edit the configuration, and that threshold was unnecessary.

## Decision

1. **`lexicon` defaults to `true`.** If the configuration does not mention it, the lexicon is on. Writing `lexicon = false` turns it off, and off means exactly what it did before: nothing is read, nothing is written, no file is created, nothing is applied, and the management service returns `LEXICON_DISABLED`.
2. **"Generated only with more than one backend" relies on the existing scope, with no new switch.** Learning and writing happen only on the `pinyin_multi::fuse` path (ADR 0037 item 10). The single-backend path and streaming segmented input do not learn.
   So the lexicon becomes dirty and `lexicon.jsonl` is written only when a session with two or more pinyin backends makes an explicit selection. The file itself is created on the first write.
3. **The directory and lock file are still created when the lexicon is opened.** `Lexicon::open` creates the 0700 directory and takes `<file>.lock` at startup (the management service of ADR 0041 and the command line rely on the lock to coordinate). A single-backend deployment therefore gains an empty directory and a lock file, but no `lexicon.jsonl`.
   It is not decided at startup based on the number of backends, because backends can be registered at runtime (ADR 0035), so the count at startup is not reliable.
4. **The privacy boundary is unchanged.** It is stored only on this machine; the file is 0600; nothing goes into logs; sensitive input fields are not learned; backspace undo applies; `--lexicon-forget`/`--lexicon-clear` and `pinshuo lexicon` all work as before. Turning the default on means that words the user chooses start being recorded on this machine by default, so the release notes must say how to turn it off.
5. **Tests do not touch the real data directory.** With the default on, integration test configurations that start the frontend service always write `lexicon_path = "off"` (memory only). Tests of the "off" case explicitly write `lexicon = false`.

## Consequences

- Existing deployments: a Gateway that does not mention `lexicon` starts recording words after the upgrade (when there are multiple backends). `deploy/gateway.toml` drops `lexicon = true` and keeps only the `lexicon_path` that points to the mounted directory.
- To turn it off: `lexicon = false`, then restart the Gateway. An existing `lexicon.jsonl` is not deleted; use `pinshuo-gateway --lexicon-clear` or delete the file.
- Not verified: the default configuration was not run on a real machine with multiple backends. It was verified only with the integration tests using fake backends and the configuration unit tests (`config::tests::lexicon_defaults`, `lexicon_can_be_switched_off`, and the "off" case in `client_multi_pinyin`).
