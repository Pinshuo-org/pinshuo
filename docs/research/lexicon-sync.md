# Research: syncing the personal lexicon between devices

Research date: 2026-12-19. Status: research note, not a decision. Nothing here is implemented. The decision record that takes it forward is ADR 0061 (Proposed).

**Provenance.** This note is the final report of a read-only agent session, lightly edited. The session could read files but could not run anything (the shell was refused), so every statement about runtime behaviour is "not verified", and code citations were not all re-checked by a second reader. Treat file and line references as pointers to verify before relying on them. No user data (history, collector events, retained audio, the personal lexicon) was read.

**Scope and limits.** Read-only, as asked. Bash was refused in this session, so I read files with Read, Glob and Grep only. Nothing was built or run, and no user data was read. "Not verified" marks what the code does not settle.

## 1. What to sync, and sensitivity

| Data | Evidence | Sensitivity | Verdict |
| --- | --- | --- | --- |
| Personal lexicon `lexicon.jsonl` | `gateway/src/lexicon.rs`; 0037 items 17–18 | High: names and private terms; plaintext, 0600 | Only candidate for v1, opt-in, encrypted |
| Voice hotwords, voice terms | `hotwords/`, `voice-terms/` (0008, 0043); `gateway/src/vocabulary.rs` | Medium; sent to azure (`deploy/gateway.toml:33`); the directory may be Taijie's (0038 consequences) | Phase 5. Same deletion problem as the lexicon |
| Settings (`settings.rs`, about two dozen keys) | `crates/pinshuo-config/src/settings.rs` | Low, but several are machine-bound: `voice-key`, `voice-screen`, `voice-position`, `engine-restart-*`, `voice-suffix-blacklist` (program ids), `speech-engines` and `pinyin-engines` (depend on installed backends) | Not in v1; review each key |
| Candidate job outputs | `scripts/lexicon-candidates.py` docstring; `~/.local/state/pinshuo-candidates/` | Low to medium: derived from repo docs | Sync the effects (lexicon, hotwords), not `seen.txt` or `applied.json` |
| Librime user dictionary `*.userdb` | `deploy/pinshuo-install.sh:341,357`; 0037 item 9 | High: a second store of the same kind of words, engine-owned | Out of scope, but it will diverge from the lexicon |
| Speech history and retained audio | `deploy/pinshuo.sh:46–47`; 0056, 0058 | Audio is very high | Never sync. The Linux `history/` directory holds both the lexicon and the audio, so do not sync it as a folder |
| Collector events | 0049; `deploy/pinshuo.sh:49` says keep them out of any syncing directory | High | Never |

**Per-machine, never sync:** socket directory, `.lock`, `.tmp`, `.bak`, Wanxiang build output, `voice-suffix-override` (runtime directory), candidate state files, and any device key.

## 2. Merge semantics

| Rule | Idempotent | Commutative | Verdict |
| --- | --- | --- | --- |
| Newest file wins | yes | yes | Loses the other device's learning. Reject |
| `max(count)` per key | yes | yes | Lossy (3 + 3 gives 3). Safe for imports |
| `sum(count)` | **no** | yes | Each re-sync doubles counts. Reject |
| Per-device counter `{device: count}`, merged by per-device max; `last_used` by max | yes | yes | Merge is exact per device. **Recommended**, but the effective count must be a max over devices, not their sum (see section 9) |
| Event log keyed by event id | yes | yes | Exact; needs compaction. Alternative |

**Sum fails in practice.** The daily job runs `--apply` (imports at count 3, 0038 addendum). If two machines import the same entry, sum gives 6, which passes the first-place threshold of 5.0 (0037 item 8). That breaks the guarantee that imports never take first place.

**Deletions have no record.** `Lexicon::forget_entry` (`gateway/src/lexicon.rs:414–431`) and the CLI `remove` (`pinshuo-config/src/lexicon.rs:236–248`) delete the row and write nothing. Any union sync would revive it. Tombstones `(letters, text) → deleted_at` are needed; a later learn revives the row.

**Command names in the draft are wrong.** The CLI subcommand is `remove` (`main.rs:553`). There is no `export`. `import` exists (`main.rs:601`). `lexicon list --json` is the nearest thing to export.

**Format and old Gateways.** `VERSION = 1` in both copies (`gateway/src/lexicon.rs:36`, `pinshuo-config/src/lexicon.rs:25`). An old Gateway reading v2 gets `Err`, renames the file to `.bak` and starts empty (`lexicon.rs:250–263`). Its next flush then writes v1 over the live path. The draft's "fails closed" is inaccurate. Option: keep `lexicon.jsonl` as v1, the local view, and put counters and tombstones in a sidecar (`lexicon.sync.json`) that old Gateways ignore. Cost: reconciling when an old Gateway edits the view.

**Validation.** `read_file` checks lowercase ASCII letters, non-empty text and count > 0 (`lexicon.rs:809–815`). Any bad line rejects the whole file (`lexicon.rs:797–825`). So one bad synced row would move the whole local lexicon to `.bak`. Imports need per-row checks using the `upsert` admission rules (`lexicon.rs:471–488`; the letters rules at 477 and 481, the text rules at 487), with per-row rejection. Other gaps: `score()` uses `saturating_sub`, so a future `last_used` never decays (`lexicon.rs:692–695`); count is clamped to `u32::MAX` (`lexicon.rs:819`). Clamp both on import.

**Capacity.** Default 5000, range 1–100000 (`config.rs:523, 983–985`). Eviction removes the lowest score on open and on every write (`lexicon.rs:344–352, 605–619, 698–715`). If device A evicts a row that device B still holds, B re-sends it and it returns. Apply capacity to the merged state with a deterministic rule, and keep evicted keys as tombstones. (Revised 2026-12-19: eviction records no deletion, so a peer's copy can bring the row back; see section 11.)

## 3. Transport options

| Option | Who holds data | What to build | Failure | Fit with 0049 (off input path, bounded) |
| --- | --- | --- | --- | --- |
| Manual export/import (CLI) | User's files | `export` (missing); merge-aware `import` (exists, `main.rs:601–630`) | None automatic | Fits |
| Synced folder, one encrypted file per device | User's sync tool | Encrypt; read others' files; merge | Sync conflicts avoided by per-device names | Fits: timer-driven, no network code |
| Git (private repo or NAS Gitea) | Git host | Encrypt before commit | History keeps deleted words and old versions, which breaks deletion. The repo uses NAS Gitea only for `sync-main` (`.gitea/workflows/sync-main.yml`) | Poor |
| Relay container (like the collector) | User's host | Server, auth, TLS, ciphertext only | New service; metadata visible | Fits if pull-only |
| Direct Gateway-to-Gateway on LAN | Both Gateways | New listener and auth; there is no auth today (0041 consequences); non-loopback addresses refused by default (0055 item 4) | Both must be up | Poor: the Gateway would become a client, against 0049 item 1 |
| Hash-derived rendezvous (draft) | Relay or folder | Key derivation and key split | Same as its transport | Depends on transport; the hash is only a name |

## 4. Who writes the file

The Gateway holds the lock and the in-memory state; the CLI writes through `AdminService` (0041); the file lock refuses a second writer (`pinshuo-config/src/lexicon.rs:315–331`).

- **Sync inside the Gateway.** One writer and an in-memory merge. But the Gateway becomes a network client, which 0049 item 1 forbids for export.
- **Separate tool over `AdminService`.** Keeps the Gateway network-free, like the collector. Needs new RPCs in either case:
  - a snapshot that carries counters and tombstones (new optional fields on `LexiconEntry` are allowed; update `crates/pinshuo-proto/tests/admin_contract.rs`);
  - `LexiconMerge(rows)`, returning a per-row outcome and applied under the write lock. `LexiconUpsert` is not enough: it sets the count and sets `last_used` to now (`lexicon.rs:459–504`), which would reset decay.
- **CLI:** `pinshuo lexicon export` and `merge --dry-run`. Corrected in phase 2 (section 10): both are file only and never connect to the Gateway, which has no RPC for them; the 0041 routing was not used.

## 5. Privacy and security

- **Exception to 0037 item 18.** Item 18 keeps the lexicon on this machine, in plaintext, with no cloud. Line 135 gives up cloud sync. A new decision must supersede item 18 for an opt-in path, and mark the top of 0037 per `docs/decisions/README.md`.
- **Encryption.** Use an AEAD with a key shared by the user's devices. Libraries not checked for licence or image size.
- **Keys.** No device identity exists (the only `boot_id` is in `gateway/src/export.rs`). On Linux, 0600 via `#[cfg(unix)]` (`lexicon.rs:762–777`). On Windows there are no mode bits, and no keyring code was found. Undecided.
- **Revocation.** None in the design. Removing a device means rotating the key and re-encrypting.
- **Poisoning.** Loopback TCP lets any local process write (0041 consequences; 0055 item 4). Validate every row, cap imported counts, and clamp `last_used` to now.
- **Logs.** Counts only, as 0037 item 18 and 0041 item 5 require. Extend `logs_never_contain_learned_text_or_letters` (`lexicon.rs:1485`).

## 6. Windows and macOS

Verified by reading the code and the deploy files on 2026-12-19 (second pass, by the Windows persistence task). Nothing was run on Windows or Docker Desktop.

- **Windows, development compose (`deploy/windows/compose.yaml`, ADR 0055).** The gateway mounted only the `history` named volume (`pinshuo-history`) plus the run and vocabulary mounts and `gateway.toml`, and `deploy/windows/gateway.toml` set no `lexicon_path`. The claim holds, but the path in the first pass was wrong. The compose sets `user: root`, so the image's `USER pinshuo` (`gateway/Containerfile:78–79`) does not apply. HOME is root's home from the image's `/etc/passwd`: `glibc` requires `filesystem`, which requires `setup` (which provides `/etc/passwd`), and `filesystem` owns `/root`. `XDG_DATA_HOME` is not set anywhere in the Windows deploy. The default therefore resolves to `/root/.local/share/pinshuo/lexicon.jsonl` (`path_from_setting`, `gateway/src/lexicon.rs:721–739`). That is in the container's writable layer, so it is lost when the container is recreated. **Inferred from code and package metadata; not run.**
- **Fix (ADR 0061 item 8).** A dedicated named volume `pinshuo-lexicon`, mounted at `/var/lib/pinshuo/lexicon`, and `lexicon_path = "/var/lib/pinshuo/lexicon/lexicon.jsonl"` in `deploy/windows/gateway.toml`. A separate volume rather than the `history` one, so the lexicon sits beside nothing else; the history directory is the one the Linux research warns about (it holds audio on Linux). Checks: `deploy/tests/windows-compose-lexicon.sh` (renders the compose with `docker compose config`, with `DOCKER_HOST` pointed at a missing socket) and the Gateway test `the_windows_config_keeps_the_lexicon_in_its_own_volume`. **Not verified:** that the data survives a real `docker compose up` after an image change on Docker Desktop.
- **Windows, one-click installer (`deploy/windows/pinshuo-install.ps1`).** It creates only the `pinshuo-run` volume, and its generated `gateway.toml` lists one pinyin backend (wanxiang). With one pinyin backend the lexicon does not learn and writes no `lexicon.jsonl` (ADR 0042), so there is nothing to lose and it was not changed. If the installer ever lists a second pinyin backend, it needs the same volume. The "user lexicon" in its help text means Wanxiang's `*.userdb` in the data directory, not `lexicon.jsonl`.
- **Linux, for comparison.** `deploy/pinshuo.sh` mounts the host `~/.local/share/pinshuo/history` at `/var/lib/pinshuo/history`, and `deploy/gateway.toml` sets `lexicon_path = "/var/lib/pinshuo/history/lexicon.jsonl"`. So on Linux the lexicon shares a host directory with the retained audio (`history/audio`, mode 0700). `deploy/gateway.toml:57` has `speech_audio_retain_dir` uncommented, although the comment above it says "off by default", so the shipped Linux config appears to retain audio. That needs the owner's confirmation; it is not changed here. `deploy/pinshuo-install.sh` mounts neither the history directory nor a lexicon path, but its config has one pinyin backend, so the lexicon is inert there too.
- **macOS.** No frontend or deploy yet (`frontends/macos` is "planned", AGENTS.md). The Gateway location is undecided. The default path follows XDG and HOME (`lexicon.rs:721–739`), which is `~/.local/share`, not the Apple convention.

## 7. Tests

- No property-test crate in the repo. Options: a seeded PRNG in the test (no new dependency), or `proptest` as a dev-dependency (licence not checked).
- **Invariants:** merge is commutative, associative and idempotent; full exchange converges; a tombstone is not revived by an older learn; counts fall only by explicit forget; no merged row breaks the admission rules; capacity results are deterministic.
- **Two-device simulation:** use `Lexicon::in_memory` with the `_at` APIs and fixed `T0`/`DAY` constants, as the existing tests do. Use two files, because the lock blocks a second writer on one path (`lexicon.rs:1345`).
- **CLI style:** the `Env` struct in `tools/pinshuo-cli/tests/cli.rs` (temp dirs, cleared environment, real binary). Add a cross-read test in the style of `files_and_lock_agree_with_the_cli_library` (`lexicon.rs:1386`).
- Move the merge into `pinshuo-config`, so the Gateway and the CLI share one implementation instead of two copies held together by a test.

## 8. Plan, decision record, and the draft

**Decision record:** `docs/decisions/0061-lexicon-sync.md`. It covers scope (lexicon only), transport, the partial supersession of 0037 item 18, and default off.

**Phases**
1. **Smallest first step:** pure merge in `pinshuo-config` (no I/O, no RPC, no format change), with the property-style tests above.
2. Sidecar state plus CLI `export` and offline `merge`.
3. `LexiconSync` and `LexiconMerge` RPCs; the Gateway reads the sidecar.
4. Encrypted per-device files in a user-chosen folder.
5. Hotwords and terms, with tombstones.
A relay only if phase 4 fails.

**The earlier draft (removed).** A first draft of this note assumed a hash-derived session as the sync identity; that came from a misheard request and was dropped. What it got right and wrong, kept here so the mistakes are not repeated:
- **Holds for any design:** the merge table; per-device counters; tombstones; the format or sidecar need; the item 18 exception; capacity and validation; no learned text in logs; keep sync off the input path. Syncing `lexicon.jsonl` as a file silently loses learning: the lock is an advisory file lock on this machine (it does not travel with a copied file) and the flush rewrites the whole file (`lexicon.rs:17–20, 626–655`).
- **Hash-specific, not needed:** a hash as the session identity (a random ID or folder name does the same; a hash would only derive a name), relay-first ordering, bucket hashes (deferred), a typed or QR secret (belongs in key handling).
- **Errors in it:** "fails closed" (an old Gateway renames the file and starts empty); `forget` is `remove`; `export` does not exist; no per-row size limit in `read_file`; sum is not safe with the daily job; the librime userdb, history and audio were omitted; Windows persistence; eviction resurrection.

## Open questions and risks

- Should the first-place threshold count sums across devices? Answered in phase 1 (section 9): no. The effective count is the maximum over devices. Owner to confirm.
- Does the daily job run on every machine? If so, imports must merge by max.
- Windows persistence: fixed in the development compose (the `pinshuo-lexicon` volume, section 6). The runtime check on Docker Desktop is still open.
- Where does a device key live on Windows?
- Licences and image size for the crypto crates are not checked. The Rime and Syncthing comparisons in the draft are not verified.
- Lock wording corrected in section 10: the lock is an advisory file lock on this machine, not "process-local".
- Not verified at runtime: the root HOME path inside the Windows gateway image, and that the lexicon survives a real recreation on Docker Desktop. Checked by test: the compose renders with the lexicon volume (`deploy/tests/windows-compose-lexicon.sh`), and `deploy/windows/gateway.toml` parses and passes validation (Gateway test `the_windows_config_keeps_the_lexicon_in_its_own_volume`).

## 9. Phase 1 check (2026-12-19)

Status: partly superseded by section 11 (the owner rule of 2026-12-19). The import question at the end of this section is answered there; the rest stands as written. Written after the pure merge was built (`crates/pinshuo-config/src/lexicon_merge.rs`, ADR 0061 implementation notes). Each claim below was checked against the code. Citations were re-read with grep and the file or function was opened, unless marked otherwise.

**Confirmed (no change needed):**

- `VERSION = 1` in both copies (`gateway/src/lexicon.rs:36`, `crates/pinshuo-config/src/lexicon.rs:25`).
- `Lexicon::forget_entry` at `gateway/src/lexicon.rs:414`; CLI `remove` at `crates/pinshuo-config/src/lexicon.rs:236`.
- `read_file` at `gateway/src/lexicon.rs:787–825`: any bad line makes the whole file unreadable (checks at 809–815); count clamped to `u32::MAX` at 819.
- `score()` at `gateway/src/lexicon.rs:692` uses `saturating_sub`, so a `last_used` in the future does not decay.
- Eviction: `trim_to_capacity` at 605, `evict_lowest` at 698.
- The lock at `crates/pinshuo-config/src/lexicon.rs:315`.
- Capacity default and range: `gateway/src/config.rs:523` and 983–985.

**Corrected:**

- The admission rules are at `gateway/src/lexicon.rs:471–488`, not 483–488 (section 2 is now fixed).
- The table row "Per-device counter ... Exact" is exact for one device only. With a max over devices, two learns made before a sync collapse into one (undercount, never overpromotion). A sum over devices is wrong for the import, see below.

**Missing from the first draft, found in phase 1:**

1. **A sum double-counts existing data on the first sync, not only on the daily import.** `lexicon.jsonl` has one count per row and no device. When sync starts, the rows that an earlier import wrote (count 3) are indistinguishable from learned counts. If they are attributed to the local device and the next daily import adds 3 under a shared import slot, every imported word reaches 6. The same happens with a per-machine import slot. A maximum avoids it: the same import on the same row changes nothing. This is why the effective count is a maximum (ADR 0061 implementation notes).
2. **The CLI import only raises a row to the import count when the row is below it.** `tools/pinshuo-cli/src/main.rs` (`import_items`, around line 600–630) leaves a row at or above the import count unchanged, and writes only when it raises or creates a row. So a re-import does not refresh `last_used`. The research did not say this, and the merge mirrors it.
3. **The daily job suppresses re-proposals with `seen.txt`.** `scripts/lexicon-candidates.py` (around lines 427–447, 514) skips words already proposed, unless `--include-seen`. So a word the user deleted is normally not re-imported by the daily job. A manual `pinshuo lexicon import` has no such guard, so it can re-add a deleted word. The merge rule is that an import does not revive a tombstoned row, so this is the only path left.
4. **The CLI `add` on an existing row sets the count, it does not add to it** (`store.add`, `Lexicon::add` in `crates/pinshuo-config/src/lexicon.rs:213`). An explicit downward adjust cannot be expressed in the merge yet. It is a phase 2 decision (ADR 0061).
5. **A relearn after a forget starts from the live counts.** With tombstones, a relearn gives 1, not the old count plus one. Stale devices can still revive a row with their old count plus one.

**Not verified in phase 1:** the Windows persistence claims in section 6 (the compose mount and the default path); the librime and history points in section 1; the CLI subcommand names in section 2 and the `main.rs:553` and `main.rs:601` line numbers; the Rime and Syncthing comparisons. These are outside what the pure merge depends on.

**Open questions for the owner (from phase 1):**

- Confirm the maximum over devices as the effective count (the alternative, a sum, needs the import to be a separate additive term and a sound way to attribute existing rows at bootstrap).
- Confirm that an import on a device that has not seen a deletion may revive the row.
- Decide when tombstones can be removed (never, in phase 1).
- Confirm `MAX_COUNT = 100 000` as the clamp for synced counts.

## 10. Phase 2 check (2026-12-19)

Status: partly superseded by section 11. Gap 2 is fixed on the CLI import path by the 2026-12-19 change, and the verification counts at the end are from before that change. Written after phase 2 (sidecar, CLI export, offline dry-run) was built and tested. Each claim was checked against the code or a test run.

**Confirmed:**

- The CLI `import` path (`tools/pinshuo-cli/src/main.rs`, `read_import` and the import branch of `lexicon()`) writes what it reads. It does not read the sidecar, so a word the user removed is added back by the daily job's import.
- The view file has no origin. Reconciliation therefore treats every view row as a `learn` slot (`lexicon_merge::reconcile_view`), so a re-imported row is taken as a learn after the deletion and revives. This is the reason the origin rule from the owner decisions cannot be enforced on the CLI import path. The model enforces it (`State::apply_import`), but nothing calls that path yet.
- `gateway/src/lexicon.rs` does not read `lexicon.sync.json`; the only `sync` it mentions is `std::sync`. The Gateway's flush delay is `FLUSH_DELAY` (2 seconds). The export can therefore lag a learn by that much.
- A damaged sidecar is moved aside and the device starts again with a new id. The deletions recorded only in that file are lost (test `a_corrupt_sync_state_file_leaves_the_view_intact_and_is_rebuilt`).

**Corrected** (in ADR 0061 and this note):

- The lock is an advisory file lock on this machine. It does not protect a copied file, and it is not "process-local".
- The CLI routing is file only for export and dry-run. The 0041 routing was not used, because there is no RPC for either command and the sidecar is per-device state that the Gateway does not hold.

**Missing from the draft, found by building and testing phase 2:**

1. **A row removed before this device's first export is never recorded as deleted.** The sidecar learns rows only when it exports. A word added and removed between two exports leaves no tombstone, so a peer that still holds it brings it back on merge. The test that covers removal reads: it exports first, and a run without that export reports 0 tombstones. Mitigation today: export often. A fix needs every local change to update the sidecar, which is a phase 3 decision because the Gateway's writes are its own.
2. **Import and deletion (see the confirmed point above).** The fix needs either a view format that carries origin (a format change; the brief forbids that for `lexicon.jsonl` in this phase) or an import path that reads the sidecar and skips tombstoned rows.
3. **A peer's higher count keeps a word alive after a lower count is written here.** The effective count is the maximum over devices, so an explicit lowering on one device does not lower it on a peer that still holds a higher slot. This is the rule as built; the owner should confirm it.

**Verification:** `cargo test -p pinshuo-config` (86 passed, 0 failed); `cargo test -p pinshuo-cli` (2 unit and 36 integration tests passed, 0 failed); `cargo test -p pinshuo-gateway --test lexicon_cli` (3 passed); `cargo clippy -p pinshuo-config -p pinshuo-cli --all-targets` (no warnings in the touched files; the four `clippy::unnecessary_map_or` warnings in `crates/pinshuo-config/src/audio_store.rs` predate this work).

## 11. Owner rule change (2026-12-19) and its check

The owner decided this on 2026-12-19, the same day as this note.

**The rule.** A word a peer still has comes back. When another device's state is merged in, a row that the peer holds live is added back, even if this device deleted it. A deletion sticks only when every device that still holds the word makes it. Unchanged: the effective count is the maximum over devices; a local bulk import after a local deletion does not revive the row; a manual learn after a deletion does.

**The model change** (`crates/pinshuo-config/src/lexicon_merge.rs`). A row is live while any device slot exists. Deletions are recorded per device (`deleted_by`) instead of as one shared `deleted_at`, so a peer's deletion does not remove a row this device holds, and a peer's copy brings a deleted row back. Liveness no longer compares slot times with a deletion time. The join stays commutative, idempotent and associative (associativity without eviction); the property tests cover this. `plan` reports `added_back` separately from `added`. The CLI `import` leaves out words this device deleted and no device holds (`deleted_here`).

**Consequences** (written into ADR 0061 and accepted under the rule):

1. A stale copy or export merged after a deletion brings the row back (test `a_stale_copy_brings_back_a_row_deleted_after_it_was_written`).
2. A peer's deletion does not block this device's import. The phase 2 text said a deletion blocked imports on any device.
3. Eviction records no deletion, so an evicted word can be added again by a local import, or come back from a peer that still holds it.

**Claims checked and changed in this change:**

- ADR 0061, owner decision "never revives a tombstoned row, on any device" (for imports): narrowed to the deleting device's own bulk imports.
- ADR 0061, phase 2 "an import never revives it, on any device": removed; the liveness rules are rewritten.
- ADR 0061, capacity "each evicted row becomes a tombstone": removed (eviction records none).
- ADR 0061, phase 1 "a tombstone is not revived by an older learn": now holds for the deleting device only.
- Section 2, "keep evicted keys as tombstones": amended.
- Section 9, the open question "may an import on a device that has not seen a deletion revive the row": answered by the rule (yes, through that device's copy).
- Section 10, gap 2 (the CLI import ignores deletions): fixed on the CLI import path. Residual: a deletion made through the Gateway and not yet exported (gap 1) does not stop the import.
- Section 10, gap 1: its test was renamed from `a_row_removed_on_the_exporting_device_is_counted_as_tombstoned_by_a_dry_run` to `a_row_removed_before_the_first_export_is_not_recorded_as_deleted`.
- Section 10, the verification counts (86 config tests, 36 CLI integration tests): from before this change.

**Verification of this change** (worktree `wt/syncunion`, 2026-12-19):

- `cargo test -p pinshuo-config -p pinshuo-cli`: pinshuo-config 89 passed, 0 failed; pinshuo-cli 2 unit and 39 integration passed, 0 failed. Rerun after the formatting-only changes.
- `cargo test -p pinshuo-gateway --test lexicon_cli`: 3 passed, 0 failed. Run before the formatting-only changes, which do not change behaviour.
- `cargo clippy -p pinshuo-config -p pinshuo-cli --all-targets`: the only warnings are the four `clippy::unnecessary_map_or` in `crates/pinshuo-config/src/audio_store.rs`, which predate this work. Run before the formatting-only changes.
- `rustfmt --check`: `lexicon_merge.rs` and `main.rs` are clean now. `lexicon_sync.rs` (10 hunks) and `sync_cmd.rs` (1 hunk) had the same drift in the index version. `tests/cli.rs` had 11 hunks at HEAD and 24 now; the 13 extra are in code this change touched (not checked line by line). They were not reformatted, to avoid touching unrelated code.

**Not run:** no binary against any Gateway, live or otherwise; no container; no user data read. The non-dry-run merge is not implemented, so no test applies a merge.
