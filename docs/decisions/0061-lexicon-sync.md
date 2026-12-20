# 0061 Lexicon sync between devices: per-device counters and tombstones, merge in pinshuo-config, opt-in

Status: Proposed (2026-12-19). Nothing here is implemented except the Windows persistence prerequisite (item 8). Research: `docs/research/lexicon-sync.md`. It would partly supersede ADR 0037 item 18 (the lexicon stays on this machine, plaintext, no cloud) for an explicit opt-in path only; if accepted, mark the top of 0037 as the decision records require.

## Context

The personal lexicon (`lexicon.jsonl`, ADR 0037) is the one store of words the user taught the IME, and it lives on one machine. Syncing the file itself is unsafe: the lock is process-local, the flush rewrites the whole file, and a second writer loses the first one's learning. Merging naively is also unsafe:

- Newest-file-wins loses the other device's learning. `sum(count)` is not idempotent, and breaks the "imports never take first place" guarantee when two machines run the daily import (count 3 each, sum 6, above the first-place threshold of 5.0).
- Deletions leave no record (`forget_entry`, CLI `remove`), so any union sync would revive deleted words.
- An old Gateway that reads a newer file version renames it to `.bak` and starts empty, then writes version 1 over the live path.

## Decision

1. **Scope: the personal lexicon only**, default off, opt-in. Hotwords and voice terms come later (same deletion problem). Never sync history, retained audio, collector events, the librime user dictionary, or settings (several are machine-bound).
2. **Merge semantics:** per-device counters `{device: count}` merged by per-device maximum, `last_used` by maximum, tombstones `(letters, text) -> deleted_at` where a later learn revives the row. This is idempotent and commutative. The effective count is the maximum over the device counters, not their sum; see Implementation notes. Imports from the daily job merge by maximum.
3. **One implementation:** the merge is a pure function in `pinshuo-config` (no I/O, no RPC, no format change), used by both the Gateway and the CLI instead of two copies held together by a test.
4. **Format:** keep `lexicon.jsonl` as version 1, the local view. Counters and tombstones go in a sidecar `lexicon.sync.json` that old Gateways ignore.
5. **Validation:** every incoming row is checked with the `upsert` admission rules, per row (one bad row must not move the whole lexicon to `.bak`); clamp count and clamp `last_used` to now. Apply capacity to the merged state with a deterministic rule and keep evicted keys as tombstones so the other device cannot resurrect them.
6. **Transport is a later decision.** Order of preference from the research: manual export/import, then one encrypted file per device in a user-chosen synced folder; a relay container only if that fails. Git is poor (history keeps deleted words). Gateway-to-Gateway is poor (makes the Gateway a network client, against ADR 0049 item 1). Sync stays off the input path and bounded.
7. **Encryption and keys:** an AEAD with a key shared by the user's devices; no device identity or Windows key storage exists yet, so this is open. Logs carry counts only (extend `logs_never_contain_learned_text_or_letters`).
8. **Windows first (prerequisite; the only part already in code):** the development compose (`deploy/windows/compose.yaml`) mounted only the `history` volume and set no `lexicon_path`, so the lexicon fell into the container's writable layer (`/root/.local/share/pinshuo/lexicon.jsonl`, the container runs as root) and was lost on recreation. Fixed with a dedicated `pinshuo-lexicon` volume at `/var/lib/pinshuo/lexicon` and `lexicon_path` in `deploy/windows/gateway.toml`. The one-click installer is not affected: it lists one pinyin backend, so the lexicon never learns (ADR 0042). Not verified on Docker Desktop yet (survival across a real recreation). Sync work waits for that check.

## Phases

1. Pure merge in `pinshuo-config` with property-style tests (commutative, associative, idempotent; full exchange converges; a tombstone is not revived by an older learn; capacity is deterministic) and a two-device simulation with `Lexicon::in_memory`.
2. Sidecar state, CLI `export` and offline `merge --dry-run` (the CLI today has `remove` and `import`, no `export`).
3. `LexiconSync`/`LexiconMerge` admin RPCs (`LexiconUpsert` is not enough: it resets `last_used`).
4. Encrypted per-device files in a user-chosen folder.
5. Hotwords and terms.

## Consequences

- Given up: sync of anything but the lexicon; automatic cloud sync; revocation of a lost device (needs key rotation).
- Costs: a sidecar file, new admin RPCs, a licence and image-size check for the crypto crate.
- Way out: sync off by default; deleting the sidecar returns to a purely local lexicon.
- Open: whether the daily job runs on every machine; where a device key lives on Windows; macOS has no frontend or deploy yet.

## Implementation notes (phase 1)

Status of this section: phase 1 is implemented as a pure function in `crates/pinshuo-config/src/lexicon_merge.rs` (exported as `pinshuo_config::lexicon_merge`). It has no I/O, no RPC, no new dependency, and does not change `lexicon.jsonl` (version 1). The Gateway and the CLI are not wired to it, and the sidecar, the RPCs and the export are still open (phases 2 and 3). The module docs hold the same decisions as this section. Tests: `cargo test -p pinshuo-config` (18 of them in `lexicon_merge`).

**Effective count = maximum over the live device slots, not the sum.** A slot is `(count, at)`: a device's count and the time of its last write. The effective count is the largest live count, and the score is the Gateway's `count × 0.5^(days/half-life)`. Reasons:

- A sum double-counts the daily import, and the local file cannot tell which of its counts came from an import. Every machine that runs `pinshuo lexicon import` writes 3. Two machines give 6, past the first-place threshold of 5.0. Worse, an existing lexicon already holds imported rows as ordinary counts; the first sync would attribute them to the local device, and the next daily import would add 3 more to each. Every imported word would then reach 6. A maximum is idempotent, so neither case double-counts.
- Each learn stores `effective + 1`, not `own + 1`. A learn on a second device is then visible at once (3 becomes 4 on both). On one device the result is exactly today's value (import 3, then a learn gives 4).
- The cost: two learns on two devices made before they sync collapse into one (two concurrent learns of a word give 1). That undercounts. It cannot overpromote, and the first-place threshold (5.0) is reached only with five choices seen on one device, or with a count that a sync has already carried over.

**Local rows (no device) map to a caller-supplied device id.** `admit_local(device, rows, now)` gives each row of `lexicon.jsonl` the slot of `device`, with `at = last_used`. The id has to be unique to the machine and stable. Phase 2 should create it once and keep it in the sidecar. Two machines with the same id would overwrite each other's slot, and the merge could then lower a count. Unique ids avoid that. The id is never derived from the words.

**Imports use one shared slot, `import`.** `apply_import` raises a row to 3 only when its effective count is below 3, and it refreshes `last_used` only then. This follows the CLI's rule (`pinshuo lexicon import` leaves a count of 3 or more alone). A shared slot means the same import on many machines counts once.

**Tombstone revival rule.** `forget` sets `deleted_at` to the later of `now` and the newest slot write, so every slot written so far is dead. A row is live only if some slot has `at > deleted_at`. So:

- an older learn (before the deletion) does not revive the row;
- a learn after the deletion does, and the count starts from the live counts only (a relearn gives 1, not the old count plus one);
- an import does not revive a deleted row (`skipped_deleted`). An import is not a learn.

Known gap: a device that has not yet seen the deletion and learns the word after it will revive the row with its old count plus one. That is accepted, because the learn really did happen after the deletion. Phase 2 must not "fix" it by discarding counts on merge, which would lose learns.

**Admission (per row, `admit`).** The rules are the Gateway's: letters are a non-empty run of lowercase `a`–`z` (the read rule, stricter than `upsert`, which normalizes); text passes `check_text` (at least two characters, not all ASCII, no whitespace or control characters; the upsert rules, `gateway/src/lexicon.rs:471–488`); a device id is 1 to 64 characters from `[A-Za-z0-9_-]`; a slot count of 0 or a row with neither a slot nor a tombstone rejects that row. A bad row is listed with its index and a reason, and nothing else is rejected. Counts above `MAX_COUNT` (100 000) are clamped and counted; times above `now` (the `at`, `last_used` and `deleted_at` values) are clamped to `now`. Clamping is never a rejection.

**Capacity.** `merge_all` joins every state, prunes slots that can no longer count, and then keeps the `capacity` highest-scoring live rows. Each evicted row becomes a tombstone at `now`, so a peer cannot bring it back: its slots are not newer than `now`. Ties break on `last_used`, then on the key, so the result depends only on the inputs and `now`. For rows whose `last_used` is at or before `now` (every admitted row), the decay factor is common to all rows, so the ranking does not depend on `now`. Consequence: `merge(merge(a, b), c)` can differ from `merge_all(&[a, b, c])` when eviction fires, so a full exchange should use `merge_all`, and sync code should do the same.

**Redaction.** `State`, `LiveRow`, `LocalRow` and `RawRow` print only counts under `Debug`. `Reason` and `Rejection` carry no user data. A test checks the `Debug` and `Display` output of every merge type for the test words.

**Not decided here, and not done:**

- tombstones are never removed (dead slots are pruned, which changes no live view); garbage collection is a phase-2 decision;
- an explicit adjust (the CLI's `add` on an existing row sets the count, it does not add to it) is not in the merge; its propagation rule is for phase 2. The proposal is that it behaves like a learn: it may raise a count but should not lower one that peers have seen;
- `MAX_COUNT = 100 000` is a guess that is well above what learning produces. It needs the owner's agreement;
- whether a daily import on a device that has not seen a deletion may revive that row (see the gap above);
- whether the first-place threshold should count the sum across devices. The answer here is no, by the reasons above. The owner should confirm it, because it is a behavioural choice.
