# 0061 Lexicon sync between devices: per-device counters and tombstones, merge in pinshuo-config, opt-in

Status: Proposed (2026-12-19). Phase 1 (the pure merge) and phase 2 (sidecar, CLI export, offline dry-run) are implemented in `pinshuo-config` and `pinshuo-cli`; nothing is wired to the Gateway and there is no RPC yet (phases 3 to 5 are open). The owner's sync rule of 2026-12-19 (a word a peer still has comes back) is implemented in phases 1 and 2; see Owner decisions. Item 8 (Windows persistence) is the prerequisite already in code. Research: `docs/research/lexicon-sync.md`. It would partly supersede ADR 0037 item 18 (the lexicon stays on this machine, plaintext, no cloud) for an explicit opt-in path only; if accepted, mark the top of 0037 as the decision records require.

## Context

The personal lexicon (`lexicon.jsonl`, ADR 0037) is the one store of words the user taught the IME, and it lives on one machine. Syncing the file itself is unsafe: the lock is an advisory file lock on this machine (`lexicon.jsonl.lock`, held by the running Gateway), so it protects one copy on one machine and does not travel with a copied file; the flush rewrites the whole file, and a second writer loses the first one's learning. Merging naively is also unsafe:

- Newest-file-wins loses the other device's learning. `sum(count)` is not idempotent, and breaks the "imports never take first place" guarantee when two machines run the daily import (count 3 each, sum 6, above the first-place threshold of 5.0).
- Deletions leave no record (`forget_entry`, CLI `remove`), so any union sync would revive deleted words.
- An old Gateway that reads a newer file version renames it to `.bak` and starts empty, then writes version 1 over the live path.

## Decision

1. **Scope: the personal lexicon only**, default off, opt-in. Hotwords and voice terms come later (same deletion problem). Never sync history, retained audio, collector events, the librime user dictionary, or settings (several are machine-bound).
2. **Merge semantics:** per-device counters `{device: count}` merged by per-device maximum, `last_used` by maximum, and each device's own deletions `(letters, text) -> deleted_at`. A row is live while any device holds a copy of it, so a copy held by a peer brings a row back even when this device deleted it (the owner rule of 2026-12-19). This is idempotent and commutative. The effective count is the maximum over the device counters, not their sum; see Implementation notes. Imports from the daily job merge by maximum.
3. **One implementation:** the merge is a pure function in `pinshuo-config` (no I/O, no RPC, no format change), used by both the Gateway and the CLI instead of two copies held together by a test.
4. **Format:** keep `lexicon.jsonl` as version 1, the local view. Counters and deletions go in a sidecar `lexicon.sync.json` that old Gateways ignore.
5. **Validation:** every incoming row is checked with the `upsert` admission rules, per row (one bad row must not move the whole lexicon to `.bak`); clamp count and clamp `last_used` to now. Apply capacity to the merged state with a deterministic rule. Eviction drops the copies and records no deletion, so a peer's copy can bring an evicted row back (see the phase 2 notes).
6. **Transport is a later decision.** Order of preference from the research: manual export/import, then one encrypted file per device in a user-chosen synced folder; a relay container only if that fails. Git is poor (history keeps deleted words). Gateway-to-Gateway is poor (makes the Gateway a network client, against ADR 0049 item 1). Sync stays off the input path and bounded.
7. **Encryption and keys:** an AEAD with a key shared by the user's devices; no device identity or Windows key storage exists yet, so this is open. Logs carry counts only (extend `logs_never_contain_learned_text_or_letters`).
8. **Windows first (prerequisite; the only part already in code):** the development compose (`deploy/windows/compose.yaml`) mounted only the `history` volume and set no `lexicon_path`, so the lexicon fell into the container's writable layer (`/root/.local/share/pinshuo/lexicon.jsonl`, the container runs as root) and was lost on recreation. Fixed with a dedicated `pinshuo-lexicon` volume at `/var/lib/pinshuo/lexicon` and `lexicon_path` in `deploy/windows/gateway.toml`. The one-click installer is not affected: it lists one pinyin backend, so the lexicon never learns (ADR 0042). Not verified on Docker Desktop yet (survival across a real recreation). Sync work waits for that check.

## Phases

1. Pure merge in `pinshuo-config` with property-style tests (commutative, associative, idempotent; full exchange converges; a deletion is not revived by an older learn on the device that made it; capacity is deterministic) and a two-device simulation with `Lexicon::in_memory`. A peer's copy does revive a deleted row; see Owner decisions.
2. Sidecar state, CLI `export` and offline `merge --dry-run` (the CLI today has `remove` and `import`, no `export`). Done; see the phase 2 notes. The non-dry-run merge is not in this phase.
3. `LexiconSync`/`LexiconMerge` admin RPCs (`LexiconUpsert` is not enough: it resets `last_used`).
4. Encrypted per-device files in a user-chosen folder.
5. Hotwords and terms.

## Consequences

- Given up: sync of anything but the lexicon; automatic cloud sync; revocation of a lost device (needs key rotation).
- Costs: a sidecar file, new admin RPCs, a licence and image-size check for the crypto crate.
- Way out: sync off by default; deleting the sidecar returns to a purely local lexicon.
- Open: whether the daily job runs on every machine; where a device key lives on Windows; macOS has no frontend or deploy yet.

## Implementation notes (phase 1)

Status of this section: phase 1 is implemented as a pure function in `crates/pinshuo-config/src/lexicon_merge.rs` (exported as `pinshuo_config::lexicon_merge`). It has no I/O, no RPC, no new dependency, and does not change `lexicon.jsonl` (version 1). The Gateway is not wired to it. The CLI uses it for export and dry-run (phase 2, below), and the RPCs are still open (phase 3). The module docs hold the same decisions as this section. Tests: `cargo test -p pinshuo-config`, the `lexicon_merge` module.

**Effective count = maximum over the live device slots, not the sum.** A slot is `(count, at)`: a device's count and the time of its last write. The effective count is the largest live count, and the score is the Gateway's `count × 0.5^(days/half-life)`. Reasons:

- A sum double-counts the daily import, and the local file cannot tell which of its counts came from an import. Every machine that runs `pinshuo lexicon import` writes 3. Two machines give 6, past the first-place threshold of 5.0. Worse, an existing lexicon already holds imported rows as ordinary counts; the first sync would attribute them to the local device, and the next daily import would add 3 more to each. Every imported word would then reach 6. A maximum is idempotent, so neither case double-counts.
- Each learn stores `effective + 1`, not `own + 1`. A learn on a second device is then visible at once (3 becomes 4 on both). On one device the result is exactly today's value (import 3, then a learn gives 4).
- The cost: two learns on two devices made before they sync collapse into one (two concurrent learns of a word give 1). That undercounts. It cannot overpromote, and the first-place threshold (5.0) is reached only with five choices seen on one device, or with a count that a sync has already carried over.

**Local rows (no device) map to a caller-supplied device id.** `admit_local(device, rows, now)` gives each row of `lexicon.jsonl` the slot of `device`, with `at = last_used`. The id has to be unique to the machine and stable. Phase 2 should create it once and keep it in the sidecar. Two machines with the same id would overwrite each other's slot, and the merge could then lower a count. Unique ids avoid that. The id is never derived from the words.

**Imports use one shared slot, `import`.** `apply_import` raises a row to 3 only when its effective count is below 3, and it refreshes `last_used` only then. This follows the CLI's rule (`pinshuo lexicon import` leaves a count of 3 or more alone). A shared slot means the same import on many machines counts once.

**Deletion and revival (phase 1; the peer part is superseded by the owner rule of 2026-12-19).** Phase 1 kept one `deleted_at` per row for all devices. `forget` set it to the later of `now` and the newest slot write, so every slot written so far was dead, and a row was live only if some slot had `at > deleted_at`. So, on the device that deleted the row:

- an older learn (before the deletion) does not revive the row;
- a learn after the deletion does, and the count starts from the live counts only (a relearn gives 1, not the old count plus one);
- an import does not revive a deleted row (`skipped_deleted`). An import is not a learn.

Phase 2 keeps the last two points for the device that deleted the row only. A peer's copy, written before or after the deletion, brings the row back on merge. Phase 2 must not "fix" that by discarding counts on merge, which would lose learns. It is the consequence the owner accepted; see Owner decisions.

**Admission (per row, `admit`).** The rules are the Gateway's: letters are a non-empty run of lowercase `a`–`z` (the read rule, stricter than `upsert`, which normalizes); text passes `check_text` (at least two characters, not all ASCII, no whitespace or control characters; the upsert rules, `gateway/src/lexicon.rs:471–488`); a device id is 1 to 64 characters from `[A-Za-z0-9_-]`; a slot count of 0 or a row with neither a slot nor a deletion time rejects that row. A bad row is listed with its index and a reason, and nothing else is rejected. Counts above `MAX_COUNT` (100 000) are clamped and counted; times above `now` (the `at`, `last_used` and `deleted_at` values) are clamped to `now`. Clamping is never a rejection.

**Capacity.** `merge_all` joins every state, and then keeps the `capacity` highest-scoring live rows. Eviction drops the copies of the other rows and records no deletion, so a peer that still holds an evicted row brings it back on its next merge (the phase 1 design made each evicted row a tombstone at `now`; the owner rule replaced that, see Owner decisions). Ties break on `last_used`, then on the key, so the result depends only on the inputs and `now`. For rows whose `last_used` is at or before `now` (every admitted row), the decay factor is common to all rows, so the ranking does not depend on `now`. Consequence: `merge(merge(a, b), c)` can differ from `merge_all(&[a, b, c])` when eviction fires, so a full exchange should use `merge_all`, and sync code should do the same.

**Redaction.** `State`, `LiveRow`, `LocalRow` and `RawRow` print only counts under `Debug`. `Reason` and `Rejection` carry no user data. A test checks the `Debug` and `Display` output of every merge type for the test words.

**Not decided here, and not done:**

- deletion records are never removed (there is no pruning now; a row with only deletion records is kept); garbage collection is open;
- an explicit adjust (the CLI's `add` on an existing row sets the count, it does not add to it) is not in the merge; its propagation rule is for phase 2. The proposal is that it behaves like a learn: it may raise a count but should not lower one that peers have seen;
- `MAX_COUNT = 100 000` is a guess that is well above what learning produces. It needs the owner's agreement;
- whether the first-place threshold should count the sum across devices. The answer here is no, by the reasons above. The owner should confirm it, because it is a behavioural choice.

## Implementation notes (phase 2)

Status: implemented in `crates/pinshuo-config/src/lexicon_sync.rs` (sidecar, export, dry-run; the file I/O) and `lexicon_merge.rs` (origin in the slots, reconciliation, the plan), and in `tools/pinshuo-cli` (`lexicon export`, `lexicon merge --dry-run`, both file-only, in `src/sync_cmd.rs`; `lexicon import` also reads the sidecar to leave out words deleted here). `lexicon.jsonl` is unchanged (version 1). The Gateway, `gateway/src/lexicon.rs` and `protocol/` (including `AdminService`) are unchanged. Tests: `cargo test -p pinshuo-config` (the merge and sync modules), `cargo test -p pinshuo-cli` (the sync and import tests in `tests/cli.rs`), and `cargo test -p pinshuo-gateway --test lexicon_cli` (unchanged, still passing, which shows the Gateway's file handling is unaffected by the sidecar).

**Origin is part of the slot.** A slot is `(device, origin)`, origin `learn` (a manual learn: the CLI `add`, the Gateway's learn) or `import` (`lexicon import`, the daily job). Imports use the shared device `import`. A row is live while any slot exists. The owner rule of 2026-12-19 sets the rest:

- a deletion clears the copies in this device's state and records `deleted_by[device]`; a copy from a peer merged in later brings the row back;
- a local import skips a row that this device deleted and no device holds (`blocks_import`: no live copy, and a deletion record for this device). A manual learn always revives it;
- the effective count is the maximum over the live copies, so a row deleted here and relearned starts from the copies that are still live (a relearn with no peer copy gives 1).

A learn stores the counting maximum plus one, as in phase 1.

**Sidecar `lexicon.sync.json`** (same directory; format `pinshuo-lexicon-sync`, version 1): this machine's device id (32 hex characters from `/dev/urandom`, made once; if that cannot be read, the standard library's random hash state is used), and the rows, each with `letters`, `text`, `last_used`, `deleted_at` and `slots` (`device`, `origin`, `count`, `at`). `deleted_at` is this device's own deletion time. The file holds this device's state only; peers' states are merged in memory by the dry run and never written. It is written through a temporary file and a rename, mode 0600 on Unix, and the directory is created 0700 if missing. The Gateway does not open it.

**Reconciliation with the view** runs on every export and dry-run. The view is the input and is never written by these commands:

- a row that has this device's `learn` slot but is no longer in the view is forgotten at `now`, which records this device's deletion;
- a view row joins as this device's `learn` slot with `at = last_used`, and replaces the device's own earlier slot, so a later write from this device is its new value, even with a lower count. Peers keep their own slots, and the effective count stays the maximum over devices;
- sidecar rows that fail admission are dropped, and a note says how many.

**Damaged sidecar.** A sidecar that cannot be read (not JSON, another format name or version, too large, or unreadable) is moved to `lexicon.sync.json.bak` by export, and this device starts again from the view with a new device id. The notes say so. The view is never touched. The cost: deletions that were recorded only in the damaged file are lost, so a peer can bring a removed word back. An unreadable view refuses every operation, as in phase 1.

**Locks.** The sidecar has its own lock, `lexicon.sync.json.lock`, taken with `try_lock` only while the sidecar is written. If another process holds it, export fails with "in use" and does not wait. Export and dry-run do not take the view's lock (`lexicon.jsonl.lock`), so both work while the Gateway runs. Dry-run takes no lock and writes nothing, not even the sidecar.

**Export document** (format `pinshuo-lexicon-export`, version 1): `device`, `exported_at`, `rows` (the sidecar's row shape; rows this device deleted are included, with `deleted_at` set). Without a file name, or with `-`, it goes to standard output and the notes go to standard error. With a file name, the file is mode 0600, an existing file is never replaced without `--force`, and the view path and the sidecar path are refused as targets.

**Dry-run merge** (`pinshuo lexicon merge --dry-run <FILE...> [--capacity N]`, N from 1 to 100 000, default 5000; half-life 30 days, as the Gateway's default). `plan(device, local, incoming)` counts: `added` (not live locally, live after the merge, never deleted here), `added_back` (not live locally, live after the merge, deleted here: a peer still holds a copy), `raised` (effective count higher after), and `evicted` (by capacity, computed after the join). A merge never removes a row that a peer holds, so eviction is the only removal. JSON keys: `dry_run`, `written` (always false), `files`, `added`, `added_back`, `raised`, `rejected`, `evicted`, `clamped`, `capacity`, `via` (always `file`). Text output is one line of counts. Neither output prints a learned word, its letters or a device id. Without `--dry-run` the command exits with code 1 and says the merge is not available yet.

**Routing decision: file only, never the Gateway.** ADR 0041 routes lexicon commands through the Gateway first. Phase 2 does not, for three reasons. The Gateway has no export or merge RPC, and this phase may not change `AdminService`. The sidecar is per-device state that the Gateway would have to hold and write, and it does not do that yet. And a dry run should not depend on whether the Gateway is up. The cost: an export can lag a learn by the Gateway's flush delay (`FLUSH_DELAY`, about two seconds). Phase 3 decides whether a non-dry-run merge goes through an RPC; until then it is refused.

**Gaps found while building phase 2 (status after the 2026-12-19 rule change):**

1. **A row removed before this device's first export is not recorded as deleted (still open).** The sidecar learns rows only at export, so a word added and removed between two exports leaves no deletion record here. Two effects: a peer that still holds the word adds it as `added` (not `added_back`), and a local import can re-add it, because the import check finds no deletion. The test `a_row_removed_before_the_first_export_is_not_recorded_as_deleted` pins this. Options: write the sidecar on every local change (the CLI's file path can do it; the Gateway's changes need its write path to do it), or accept the gap and export often. This is a phase 3 decision.
2. **The CLI `lexicon import` honours deletions made on this machine (fixed in the 2026-12-19 change).** Before it routes the words (to the Gateway or to the file), `import` reads the sidecar and leaves out every word that this device deleted and no device holds (`State::import_blocked`), and reports the count as `deleted_here`. Residual: the check reads the sidecar, so a deletion made through the Gateway and not yet exported (gap 1) does not stop the import. A peer's copy brings the word back by the owner rule; that is intended.
3. **A lower count written here does not lower a peer's higher slot (not changed).** The effective count is the maximum over devices, so an explicit lowering on one device does not lower it on a peer that still holds a higher slot. The owner confirmed the maximum (below). Whether an explicit lower count should win across devices is still open.

**Owner questions for phase 3:** gap 1 (write the sidecar on every change, or accept and export often); whether an explicit lower count should win across devices (gap 3); and the open items in the owner decisions below.

## Owner decisions (2026-12-19)

- **Effective count is the maximum over devices, not the sum.** Confirmed. A word imported at count 3 on two machines stays at 3 and cannot reach the first-place threshold (5.0). The cost (two machines each choosing a word twice give 2, not 4) is accepted.
- **Sync rule: a word a peer still has comes back.** When another device's state is merged in, a row that the peer still holds live is added back, even if this device deleted it. A deletion sticks only when every device that still holds the word has made it. Consequences, all accepted with this rule:
  - a stale copy or export merged after a deletion brings the deleted row back (test `a_stale_copy_brings_back_a_row_deleted_after_it_was_written`);
  - a peer's deletion does not remove a row this device still holds, and does not block this device's import (deletions are recorded per device, not shared). The phase 2 wording "an import never revives a row, on any device" no longer holds;
  - eviction records no deletion, so an evicted word can be added again by a local import, and comes back from a peer that still holds it.
- **A local bulk import does not revive a row deleted here (narrowed).** The earlier wording was "a bulk import (`lexicon import`, the daily candidate job) never revives a tombstoned row, on any device, whether or not that device has seen the deletion". That is narrowed to the import on the device that made the deletion: it does not revive the row, and it does not stop a peer's copy from bringing the row back. A manual learn revives a deleted row on any device. The model has the origin in the slots (phase 2) and the CLI import path uses it (the `deleted_here` skip).
- Still open: `MAX_COUNT = 100 000`; garbage collection of deletion records; propagation of an explicit CLI adjust; whether an explicit lower count should win across devices (gap 3).
