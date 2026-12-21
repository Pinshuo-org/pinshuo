# Test requirements for pinyin input

This document turns "results match expectations for all input situations, including very long input, rollback, backspace and Enter" into checkable requirements, and names the test that guards each one.
When changing pinyin-related code, first check whether the corresponding requirement has changed. If it has, update this document first, then the tests.

"Staging area" means what the user has typed but not yet committed: on the synchronous path it is the pre-edit and candidate page returned by the Gateway; on the streaming segmented input path (decision 0021) it is the frontend's local list of segments.
"Prediction" means the guesses the system makes for the user: the top candidate, candidate ordering, the text chosen for each segment by streaming resolution, and the reordering of candidates by input context (decision 0022).

## How to run

| Scope | Command |
| --- | --- |
| Frontend core (retired 2026-12-20: the segment engine tests were deleted with the engine; the controller tests run with plain `cargo test -p pinshuo-frontend-core`) | `cargo test -p pinshuo-frontend-core` |
| Wanxiang backend engine layer (simulated input method, no librime needed) | `cargo test -p pinshuo-backend-wanxiang --test engine_model` |
| Gateway end to end (real Gateway plus fake backend, over gRPC) | `cargo test -p pinshuo-gateway --test client_pinyin -- long_input rolling_back random_key` |
| Properties of candidate reranking | `cargo test -p pinshuo-gateway --lib context` |
| Personal lexicon (decision 0037): the lexicon itself, log privacy, reranking, configuration | `cargo test -p pinshuo-gateway --lib -- lexicon context config personal_tests` (`cargo test` takes only one filter word per run; to run several, put them after `--`) |
| Personal lexicon: Gateway end to end (learning, injection, rollback, sensitive input) | `cargo test -p pinshuo-gateway --test client_multi_pinyin lexicon` |
| Personal lexicon: frontend core (backspace-undo marker, sensitive context carrying only its type) | `cargo test -p pinshuo-frontend-core` |
| Commit ledger (ADR 0062, phase 1): what each commit site records, caps, clears, privacy | `cargo test -p pinshuo-frontend-core --test commit_ledger` |
| Commit ledger (ADR 0062, phase 2): host-reported field kind, the local read path's comparison, the caret window | `cargo test -p pinshuo-frontend-core --test commit_ledger_read`; the fcitx5 callback: `frontends/fcitx5/tests/run-in-container.sh shell` (scenario `text-before-cursor`) |
| Pinyin lifecycle (decision 0071): stages and outcomes, how a commit ends, what the Gateway is told and counts | `cargo test -p pinshuo-chain pinyin`; `cargo test -p pinshuo-frontend-core --test pinyin_lifecycle`; `cargo test -p pinshuo-gateway --test client_status pinyin`; `cargo test -p pinshuo-gateway --test client_multi_pinyin decision_log_override` |

All of the above run in the full-package test job in `.github/workflows/rust.yml`; they do not need to be added to CI separately. Random sequences use fixed seeds; failure messages include the seed and every operation up to the failure, so they can be reproduced exactly.

## Requirements and their tests

### K Keys (frontend, `frontends/core/tests/segmented_keys.rs`)

> **Retired (2026-12-20):** the frontend's segmented streaming engine (ADR 0021 and 0046) was removed together with panel input, and its tests went with it. The rows below are kept as history; the tests they name no longer exist.

| ID | Requirement | Test |
| --- | --- | --- |
| K1 | With no composition, only letters start one; backspace, Enter, Esc, space, arrow keys, digits, punctuation and Tab are all handed back to the application: nothing is committed, drawn or requested | `key_matrix`, `keys_without_a_composition_leave_no_trace` |
| K2 | Enter commits the whole composition at once: segments with a resolution commit the selected candidate, segments without one commit the raw letters; trailing spaces are only separators and are not committed | `key_matrix` |
| K3 | Enter commits only once; Enter and backspace after the composition is empty are handed back to the application; the input method must not swallow newlines and backspaces in the application | `a_repeated_enter_commits_once`, `held_backspace_stops_consuming_exactly_when_the_composition_is_empty` |
| K4 | Digits 1 to 5 select the row of the current page; if there is no such row, the key is swallowed; 0 and 6 to 9 are swallowed and the composition is unchanged; punctuation first commits the whole composition, then hands the key back | `key_matrix` |
| K5 | Keys with Ctrl: only Ctrl+← and Ctrl+→ are accepted during a composition; the rest are handed back to the application without redrawing | `ctrl_combinations` |
| K6 | Held backspace (auto-repeat several hundred times): the composition ends exactly when the last letter is deleted, and every press after that is handed back to the application | `held_backspace_stops_consuming_exactly_when_the_composition_is_empty` |

### Q Confirm batch by batch (panel input, decision 0047)

> **Retired (2026-12-20):** the frontend's segmented streaming engine (ADR 0021 and 0046) was removed together with panel input, and its tests went with it. The rows below are kept as history; the tests they name no longer exist.

| ID | Requirement | Test |
| --- | --- | --- |
| Q1 | Selecting a prefix candidate eats only the prefix: the composition is split into a left and a right segment; the left segment holds the selected text and is locked, and the remaining letters start a new right segment that is resolved separately, with the cursor at the end of the right segment. Later typing re-resolves only the right segment; the left segment's text and revision number do not change, and no whole-string request is sent | `picking_a_prefix_candidate_splits_off_the_rest_and_typing_only_touches_the_rest` in `segments.rs`, `panel_picking_a_prefix_candidate_then_typing_only_re_resolves_the_rest` in `segmented_keys.rs` |
| Q2 | Selection can be confirmed batch by batch, and each batch leaves what was already fixed unaffected; whole-sentence refinement uses the already-selected text on the left to rank candidates for the right segment | `panel_can_pick_batch_after_batch`, `panel_picking_the_first_words_of_a_long_sentence_keeps_the_rest` (for the sentence `nihaoyanizhidaoma`, after selecting `你好呀` the remaining `nizhidaoma` is still there) |
| Q3 | Selecting a whole-segment candidate does not split the segment; in the segment engine's auto-chunk mode (no longer reachable from the product, ADR 0046 withdrawn), with the cursor at the end of a confirmed segment, typing starts a new segment; streaming mode without automatic chunking still appends and discards the selection (0021) | `picking_a_whole_candidate_does_not_split`, `typing_after_a_confirmed_segment_starts_a_new_one_only_in_panel_mode` |
| Q4 | While a prefix candidate is highlighted but not confirmed, pre-edit, space and Enter commits all carry the letters it did not eat, so letters are never lost; a segment that eats a prefix is not chunked by letter | `highlighting_a_prefix_candidate_never_drops_the_rest_of_the_letters`, `a_prefix_candidate_is_not_chunked_or_used_as_refinement_context` |
| Q5 | `consumed` missing, of the wrong length, zero, or greater than the letter count is always read as the whole segment; when the backend reports nothing, a candidate with fewer Chinese characters than the minimum syllable count is inferred as a prefix, while English, longer words, unfinished syllables and abbreviations are left alone; later updates keep the user's chosen candidate by (text, consumed length) | `a_bad_consumed_list_is_read_as_whole_segments`, `candidates_with_fewer_characters_than_syllables_are_read_as_prefixes_when_nothing_was_reported`, `an_unfinished_syllable_or_initials_are_never_guessed_as_prefixes`, `a_later_update_keeps_a_chosen_prefix_candidate_by_text_and_length` |
| Q6 | Gateway segment results carry `consumed`: a whole-segment candidate equals the letter count, a prefix candidate equals the letters it eats | `segment_results_say_how_many_letters_each_candidate_consumes` in `gateway/tests/client_multi_pinyin.rs`; frozen manifest `client_contract.rs` |

### S Staging area (frontend, `segmented_model.rs`)

> **Retired (2026-12-20):** the frontend's segmented streaming engine (ADR 0021 and 0046) was removed together with panel input, and its tests went with it. The rows below are kept as history; the tests they name no longer exist.

| ID | Requirement |
| --- | --- |
| S1 | The letters in the pre-edit always equal the letters the user typed and has not deleted: none extra, none missing; a segment with no resolution shows its raw letters |
| S2 | As soon as a segment's letters change, its old resolution and the user's selection are discarded: no candidate belonging to other letters can appear on screen |
| S3 | Late, out-of-order and duplicate resolutions cannot change the display: a revision that is not current, or a snapshot number that is not higher, is always dropped |
| S4 | The text committed by Enter = for each segment, "the selected candidate, or the letters if there is none"; after commit the composition is empty and no request is left behind |
| S5 | A candidate the user picked does not disappear because a later update arrives |
| S6 | Request discipline: a segment whose letters changed sends exactly one new request with a new revision, replacing any old request still outstanding; a segment that did not change is not re-sent; when a segment is removed, its outstanding request is cancelled |
| S7 | The window policy commits only the frontmost segment that already has a resolution and where the cursor is not inside it; the committed text equals the text they display; committed plus what remains in the composition equals everything typed |

Test method: random key sequences (letters, space, backspace, Delete, arrow keys, Ctrl+arrow keys, Home, End, highlight, paging, selection, replies, Enter, Esc) are checked against a reference model of "a flat string of letters and spaces plus a cursor"; each step checks the invariants above. `random_key_sequences_agree_with_the_flat_model` runs 600 seeds; `long_random_sessions_stay_consistent` runs 12 long sequences of 4000 steps.

### L Long input

> **Retired (2026-12-20):** the frontend's segmented streaming engine (ADR 0021 and 0046) was removed together with panel input, and its tests went with it. The rows below are kept as history; the tests they name no longer exist.

| ID | Requirement | Test |
| --- | --- | --- |
| L1 | Typing 1, 2, 63, 64, 65, 200 or 1000 letters continuously in one segment: echo, commit on Enter, backspace down to empty, and Esc all keep every letter, and returning to empty leaves no request behind | `one_long_segment_commits_every_letter_and_leaves_nothing_behind` in `segmented_keys.rs`; `very_long_input_is_kept_letter_for_letter_and_backspaces_down_to_empty` in `engine_model.rs`; `long_input_keeps_every_letter_and_backspaces_to_empty_exactly` in `client_pinyin.rs` |
| L2 | Many short segments (up to 250) commit in order; under the window policy, text commits while typing, and together they equal everything typed | `many_short_segments_commit_in_order`, `window_policy_conserves_everything_while_typing_a_very_long_text` |
| L3 | Inserting and deleting in the middle of a long segment edits in place; the other letters do not move; old candidates are discarded | `long_input_in_the_middle_of_a_segment_edits_in_place` |
| L4 | The Gateway accepts at most 64 letters per segment. The frontend does not send resolution requests for more than 64 letters (that segment keeps showing letters), and must not retry on rejection in a way that blocks the background queue; deleting back to 64 or fewer resolves again | `segmented_limits.rs` |
| L5 | The time per key does not jump as the composition grows (with 1000 letters, the average per key is under 12 ms) | `long_input_keeps_every_letter_and_backspaces_to_empty_exactly` in `client_pinyin.rs` |
| L6 | Local input of 5000 letters completes within ten seconds, with no quadratic blow-up | `typing_five_thousand_letters_is_fast` |

### B Backend engine (`backends/wanxiang/tests/engine_model.rs`)

| ID | Requirement |
| --- | --- |
| B1 | The pinyin in the pre-edit (with separators removed) always equals the letters not yet taken by a selection and not deleted |
| B2 | Backspace deletes the last letter; deleting the last one is `CANCELLED`; with no composition it is `UNHANDLED`; Esc is the same; Enter commits the raw pinyin |
| B3 | A partial selection commits the selected text immediately, the remaining pinyin stays in the pre-edit, and candidates are regenerated from the remaining pinyin; the composition ends when the last segment is selected |
| B4 | Letter conservation: typed = deleted by backspace + discarded by Esc or reset + committed by Enter + consumed by selections + still in the pre-edit |
| B5 | Every result that returns candidates has a larger snapshot number; a selection with an old snapshot is always `STALE_SNAPSHOT` and changes no state; an out-of-range index is `INVALID_CANDIDATE` |
| B6 | Rollback: backspace k times and type the same letters back, and the pre-edit and candidates are exactly as before; reset plus replay is exactly the same as a fresh session (dirty state includes mistyped letters, a longer leftover, backspaced letters, and partial selections) |
| B7 | Two sessions typed interleaved do not affect each other |

### G Gateway end to end (`gateway/tests/client_pinyin.rs`)

| ID | Requirement | Test |
| --- | --- | --- |
| G1 | Very long input through the Gateway loses no letters; backspacing letter by letter ends the composition exactly at the last letter, and one more backspace hands it back to the application | `long_input_keeps_every_letter_and_backspaces_to_empty_exactly` |
| G2 | Rollback: backspace and retype, rollback after paging, reset plus replay; the page, candidates, total and highlight all match fresh input; the snapshot number is new, and old snapshots are rejected | `rolling_back_by_backspace_or_reset_gives_the_same_page_as_typing_fresh` |
| G3 | Random key sequences (letters, backspace, Esc, paging, digit selection, reset) are checked against the reference model; at each step the pre-edit, candidate page and committed text match; a built-in coverage counter makes the test fail on its own if the sequence drifts, rather than running idle | `random_key_sequences_agree_with_the_reference_model` |

### P Prediction: candidate reranking (unit tests in `gateway/src/frontend/context.rs`)

| ID | Requirement |
| --- | --- |
| P1 | Reranking is a permutation: nothing is lost, nothing is duplicated, and the content and source of each candidate are unchanged |
| P2 | Reordering happens only within groups: each position's group (letters consumed, whether ASCII) is unchanged, and coverage priority is not broken |
| P3 | The return value is honest: true is returned only if a candidate changed position |
| P4 | Within a group: candidates with a bonus of at least 0.2 move to the front in descending bonus order, ties keep their original order; the rest keep their original order after them; with no strong enough signal, nothing moves |
| P5 | Idempotent: reranking twice equals reranking once (paging does not make candidates jump around) |
| P6 | The first item can only be replaced by a candidate in the same group that has a strong enough signal and a higher score than it |
| P7 | A context of one million characters keeps only the last 256; reranking 2000 candidates takes under two seconds |
| P8 | Signals only look near the cursor: words that appeared outside the last 256 characters are not signals |

### M Personal lexicon (decision 0037; unit tests in `gateway/src/lexicon.rs`, `context.rs`, `config.rs`, and `gateway/tests/client_multi_pinyin.rs`)

The test names below were checked one by one against the actual code (2026-12-14), and were run in the full-package test job.

| ID | Requirement | Test |
| --- | --- | --- |
| M1 | Learning: without an explicit selection there is no entry; the first selection is only recorded, with no bonus; a long sentence selected in several pieces gives one entry per piece; the key is the segment of consumed letters, and apostrophes and case do not create new entries | `no_entry_without_learning`, `first_selection_records_without_bonus`, `apostrophes_and_case_share_one_entry`, `each_piecewise_selection_is_its_own_entry` in `lexicon.rs`; `lexicon_prefix_selection_is_keyed_by_consumed_letters` in `client_multi_pinyin.rs` |
| M2 | Learning gate: pure ASCII, single characters, text equal to the letter echo, longer than the maximum length, empty letters, and sessions marked as not to learn are all not written; the only write entry point is `consider` | `gates_reject_each_excluded_case` in `lexicon.rs` |
| M3 | Decay and capacity: the score halves every half-life; when over capacity, the lowest score is evicted; selecting the word again adds one to the count and updates the time | `score_halves_over_the_half_life`, `eviction_removes_the_lowest_score_first`, `count_grows_and_last_used_updates` in `lexicon.rs` |
| M4 | Rollback: undoes the most recent write (a new entry is deleted, a repeated one is decremented); cannot be undone after a newer write, or after 5 seconds | `rollback_removes_a_new_entry`, `rollback_decrements_a_repeated_entry`, `rollback_refused_after_a_newer_write`, `rollback_refused_after_the_window` in `lexicon.rs`; `lexicon_retract_rolls_back_and_a_newer_write_blocks_it`, `lexicon_retract_without_a_lexicon_or_a_write_is_harmless` in `client_multi_pinyin.rs` |
| M5 | Deletion: deleting one entry or clearing all leaves neither in memory nor in the file, and they do not come back from the file; offline commands refuse to run while the Gateway holds the lock, and only print counts | `forget_removes_one_entry`, `clear_removes_all_entries` in `lexicon.rs`; `lexicon_cli_forget_and_clear_edit_the_file`, `lexicon_cli_refuses_while_the_lock_is_held` in `gateway/tests/lexicon_cli.rs` |
| M6 | Storage: round trip across restart; decay continues after restart; file 0600, directory 0700; a corrupt file is kept as `.bak` and the lexicon starts empty; background flush does not block lookups; a write failure does not affect returned results | `restart_round_trip`, `decay_continues_across_restart`, `file_and_directory_are_private`, `corrupt_file_is_kept_as_bak`, `flush_does_not_block_a_lookup`, `a_failing_flush_is_only_a_status` in `lexicon.rs` |
| M7 | Personal view: letters are a prefix, and only entries with `count >= 2` enter the view; count 1 gives no entry; apostrophes do not affect matching | `view_matches_prefix_entries_with_count_two_or_more`, `count_one_gives_no_view_entry`, `view_ignores_apostrophes` in `lexicon.rs` |
| M8 | Privacy: after learning, rollback, deletion, eviction, or a failed flush, the logs contain no learned text and no letters for it (add a log line that prints the entry, and this test must fail) | `logs_never_contain_learned_text_or_letters` in `lexicon.rs` |
| M9 | Reranking: `None` and an empty lexicon are exactly as before (the 0022 tests are unchanged); count 1 gets no bonus; no crossing of groups; weak signals do not move anything; below the first-position threshold the head cannot change, at the threshold it can; context bonus and personal bonus add; for random candidates and lexicons the rules always hold | `personal_none_is_identical_to_the_old_path`, `no_personal_entries_leaves_order_unchanged`, `personal_signal_never_crosses_groups`, `weak_personal_signal_keeps_order`, `below_the_first_position_threshold_the_head_stays`, `at_the_first_position_threshold_the_head_is_replaced`, `context_and_personal_bonus_add`, `rerank_rules_hold_for_random_candidates_and_lexicon` in `context.rs` |
| M10 | Self-learning backends: the factor is applied only when all sources self-learn; mixed sources get the full bonus; unknown backends are treated as non-learning; candidates from the fake self-learning backend configured in `client_multi_pinyin` get no boost | `self_learning_factor_applies_only_when_every_source_learns`, `mixed_sources_get_the_full_bonus`, `unknown_backend_is_non_learning` in `lexicon.rs` or `pinyin_multi.rs`; `lexicon_self_learning_backend_gets_no_boost` in `client_multi_pinyin.rs` |
| M11 | Scope: a word selected repeatedly moves earlier in the next composition (it takes effect steadily from the third selection; see the calibration section of decision 0037); a word reaching the threshold replaces the head; the single-backend path and `PinyinResolve` are unchanged; with it off there is no file and the order does not change | `lexicon_word_selected_repeatedly_moves_earlier`, `lexicon_entry_reaching_the_first_position_threshold_becomes_the_first_candidate`, `lexicon_single_backend_and_resolve_are_unchanged`, `lexicon_disabled_creates_no_file_and_changes_nothing` in `client_multi_pinyin.rs` |
| M12 | Injection: injected only when `count >= 2` and the engines did not supply it; engine-supplied candidates are not duplicated; count 1 is not injected; injected candidates go at the end of their group, and reach the first position only past the threshold; the number is capped; the ranges of modes `off`, `full` and `prefix` are each respected; candidates without sources do not crash anything that reads `sources` | `injects_what_the_engines_missed`, `does_not_duplicate_an_engine_candidate`, `count_one_is_not_injected`, `injected_candidates_sit_at_the_end_of_their_group`, `injected_head_needs_the_threshold`, `injection_is_bounded`, `injection_modes_limit_what_is_injected` in `pinyin_multi.rs`; `a_lexicon_candidate_has_no_primary_source` in `pinyin_merge.rs` |
| M13 | Selecting an injected candidate: for a whole preedit, the committed text, all paths reset, and no backend is asked to select; for a prefix, it commits, replays the remaining letters in order, and the next candidates are for the remaining letters; engine state stays stable (no path left in the composition, `lane_dirty` empty after success, reset failure retried before the next composition); a slow secondary path leaves the composition; when replay fails on every path, the text is still committed and the composition ends; an old snapshot is rejected; the count increases and can be rolled back | `lexicon_injects_a_whole_preedit_candidate_and_selecting_it_commits`, `lexicon_injected_prefix_candidate_replays_the_remaining_letters`, `lexicon_engine_state_stays_clean_after_an_injected_select`, `lexicon_slow_secondary_lane_leaves_the_composition`, `lexicon_replay_failing_everywhere_commits_and_ends_the_composition`, `lexicon_stale_snapshot_on_an_injected_candidate_is_rejected`, `lexicon_injected_selection_counts_and_rolls_back`, `lexicon_injected_prefix_replay_is_batched_where_the_backend_declares_key_batch` in `client_multi_pinyin.rs` |
| M14 | Sensitive: a composition marked sensitive (even with `context_rerank = false`) produces no entry, and later normal compositions learn as usual; the sensitive marker carries only a type, with no program identifier and no text | `lexicon_sensitive_marker_creates_no_entry_even_with_context_rerank_off` in `client_multi_pinyin.rs`; `sensitive_field_sends_the_kind_only`, `kind_only_is_for_sensitive_fields_alone` in the frontend core `input_context.rs` (unit tests); `a_sensitive_kind_only_context_rides_on_the_first_key` in `frontends/core/tests/retract_commit.rs`; the fcitx5 shell scenario `context-sensitive` in `pinyin` (checks that no program identifier or text leaks; fcitx5 does not hand password-field keys to the input method, so the type itself is only verified in the core tests) |
| M15 | Undo marker: only a backspace immediately after a commit sends `retract_last_commit`; nothing else does; after that, backspace is still handed back to the application | `retract_flag_is_sent_only_for_the_immediate_backspace`, `another_key_between_the_commit_and_backspace_closes_the_window`, `backspace_while_composing_is_not_a_retract`, `a_failing_retract_does_not_block_the_backspace` in `frontends/core/tests/retract_commit.rs`; the frozen field table `crates/pinshuo-proto/tests/client_contract.rs` contains `retract_last_commit` |
| M16 | Configuration: default values, invalid values are rejected, `lexicon_path = "off"` | `lexicon_defaults`, `lexicon_invalid_values_are_rejected`, `lexicon_path_off_keeps_it_in_memory` in `config.rs` |
| M17 | Replay evaluation: `pinyin_eval replay` prints, on one recording, three lines for "first path only, fusion lexicon off, fusion lexicon on" with top-1 and top-5, grouped by "all / first seen / repeated"; does not connect to backends | Run by hand (command in the calibration section of decision 0037; results recorded there); no automated test, because it needs the raw candidates it collects |
| M18 | Whole-sentence correction (decision 0044): a voted sentence is not replaced, and the correction candidate written in the lexicon's spelling follows right after it; it ranks first only when its score reaches the first-position threshold; count 1 is not corrected; it can be switched off; an engine candidate with the same text is not duplicated; when the list is already full the correction is not cut off; a sentence whose letters do not match is not corrected; after a correction candidate is selected, the corrected whole sentence is committed and the composition ends | The 8 unit tests in `lexicon_correct.rs`; `a_correction_follows_the_voted_sentence_and_does_not_replace_it`, `a_correction_takes_the_first_place_only_at_the_first_threshold`, `a_count_of_one_gives_no_correction`, `corrections_can_be_switched_off`, `an_engine_candidate_with_the_same_text_is_not_duplicated`, `a_correction_survives_when_the_list_is_already_full`, `a_sentence_with_other_letters_is_not_corrected` in `pinyin_multi.rs`; injected words are not cut off by the cut line: `an_injected_word_survives_when_engines_fill_the_list`, `a_full_list_without_injected_words_is_cut_as_before`, `injected_words_beyond_the_line_never_displace_the_first_item`; injected word positions: `an_injected_word_takes_the_last_slot_of_the_first_page`, `a_short_group_gets_the_injected_word_at_its_end`; `lexicon_correction_adds_the_personal_spelling_after_the_voted_sentence`, `lexicon_correction_stays_second_while_the_entry_is_below_the_first_threshold`, `lexicon_correction_takes_the_first_place_at_the_first_threshold`, `lexicon_correction_can_be_switched_off` in `client_multi_pinyin.rs`; on a real machine: an isolated Gateway connected to real backends, with on/off comparison (results recorded in decision 0044) |

Replay evaluation (the entry condition for tier 3 of decision 0037) is not a test: `cargo run --release -p pinshuo-gateway --example pinyin_eval -- replay --corpus <corpus> --raw <raw results> --backends <backend,…> (--log <selection log> | --synth <count>)` prints the top-1 and top-5 for the three lines of first path only, fusion lexicon off, and fusion lexicon on (M17).

### C Commit ledger (ADR 0062 phase 1; `frontends/core/tests/commit_ledger.rs`)

The ledger remembers, in memory only, what the frontend committed into an input context. Nothing reads it yet, so these requirements are about what is recorded, not about any visible behaviour.

| ID | Requirement | Test |
| --- | --- | --- |
| C1 | Every commit site records the exact text it hands to the framework, with its kind (pinyin, symbol, panel, voice), in commit order; `last_of(Voice)` returns the most recent voice commit | `entries_keep_order_and_kind`, `each_commit_site_records_its_kind` |
| C2 | At most 32 entries; when a 33rd arrives the oldest is dropped | `entry_count_is_capped_at_32` |
| C3 | At most 256 code points in total, counted with `chars()` (a three-byte character counts once); a text longer than 256 code points is not kept and clears the ledger, so an older entry never looks like the most recent commit | `code_points_are_capped_at_256_chars_not_bytes`, `a_text_over_the_cap_clears_the_ledger` |
| C4 | Default-deny: a commit into a field that is unknown (`Unspecified`), `Sensitive`, or a kind not listed as recordable records nothing, and clears the older entries; pinyin with no reported field kind records nothing | `unknown_and_sensitive_fields_record_nothing`, `pinyin_without_a_reported_field_kind_records_nothing` |
| C5 | A voice commit is recorded as committed, voice suffix included | `voice_commits_are_recorded_as_committed` |
| C6 | The ledger is cleared on focus out, application reset, caret move and session close (and when the Gateway forgets the session) | `focus_out_clears`, `application_reset_clears`, `caret_move_clears`, `session_close_clears` |
| C7 | Memory only: the text never reaches the log callbacks, and `Debug` output of entries and the ledger does not print text | `ledger_text_never_reaches_the_log`, `debug_output_hides_the_text` |
| C8 | Every commit call into the framework in `frontends/core/src` goes through `commit_text`, the single recording path | `every_commit_call_goes_through_the_helper` (source scan) |

Phase 2 (ADR 0062; `frontends/core/tests/commit_ledger_read.rs`) adds a field kind that does not depend on the input context and a read path that only compares. Still nothing deletes.

| ID | Requirement | Test |
| --- | --- | --- |
| C9 | A kind reported by the host records a pinyin commit even when the adapter sent no input context (`PINSHUO_CONTEXT` off) | `c9_a_host_reported_kind_records_without_an_input_context` |
| C10 | A host that cannot tell the kind and an adapter that sent no context still record nothing (default-deny stays) | `c10_a_host_that_cannot_tell_still_records_nothing` |
| C11 | `Sensitive` from either the host or the input context wins, so nothing is recorded | `c11_sensitive_from_either_source_wins` |
| C12 | The comparison looks at the most recent entry only: it matches when the text before the cursor ends with it; an empty ledger gives `Unknown` | `c12_check_tail_compares_the_most_recent_entry_only` |
| C13 | Through the controller the read path answers `Match`, `Mismatch` (the application changed the text, or has not caught up), or `Unknown` (no ledger entry, or no surrounding text) | `c13_the_read_path_answers_match_mismatch_and_unknown` |
| C14 | The read path never reads when the field is, or has become, one that may not record | `c14_the_read_path_never_reads_in_a_sensitive_field` |
| C15 | Decision B: by default every caret event clears the ledger and its delay after the last commit is logged as a number; with an own-commit window set, an event inside it leaves the entry and a later one clears it; the log never carries text | `c15_a_caret_event_clears_by_default_and_ignores_our_own_commit_when_asked` |

After the text went in (ADR 0064 step 7; `frontends/core/tests/voice_lifecycle.rs`): a voice commit that the ledger holds is watched for five seconds, and the utterance ends `Settled` or `Undone`. Nothing deletes and nothing reads the application's text.

| ID | Requirement | Test |
| --- | --- | --- |
| C16 | When the window (`SETTLE_WINDOW`, 5 s) runs out the utterance is `Settled`, not before | `the_window_running_out_settles_a_committed_text` |
| C17 | Backspace as the first key after the commit is `Undone`, also before the Gateway has said the segment ended; a later timer changes nothing | `backspace_as_the_first_key_after_the_commit_is_undone`, `backspace_before_the_segment_has_ended_is_undone_too` |
| C18 | Any other first key is `Settled`, and a Backspace after it is not `Undone` | `any_other_first_key_settles_the_text`, `backspace_as_the_second_key_is_not_undone` |
| C19 | A caret move, focus out or application reset (the ledger being cleared) and a newer commit end the older one `Settled` | `a_caret_move_or_focus_out_settles_the_text`, `a_newer_voice_commit_settles_the_older_one` |
| C20 | A commit the ledger does not hold (unknown or sensitive field, IBus, TSF) is `Settled` at once: there was never anything to undo | `a_commit_the_ledger_does_not_hold_has_no_undo_window` |
| C21 | The outcome lines in the log hold names only, never the text | `the_outcome_lines_in_the_log_never_hold_the_text` |

Statistics on those two outcomes (ADR 0064 step 8; `frontends/core/tests/voice_lifecycle.rs`, `gateway/tests/client_status.rs`, `crates/pinshuo-proto/tests/client_contract.rs`, `frontends/ui/src/settings_panel.rs`): the frontend reports each outcome once, the Gateway counts it in a tap, and the settings page shows the totals.

| ID | Requirement | Test |
| --- | --- | --- |
| C22 | The frontend tells the Gateway once per utterance, as `Settled` or `Undone`, whichever way it ended (timer, key, ledger clear, newer commit, a commit the ledger did not hold); the timer after an `Undone` reports nothing | `the_window_running_out_settles_a_committed_text`, `backspace_as_the_first_key_after_the_commit_is_undone`, `a_newer_voice_commit_settles_the_older_one`, `a_caret_move_or_focus_out_settles_the_text`, `a_commit_the_ledger_does_not_hold_has_no_undo_window` |
| C23 | The Gateway counts `Settled` and `Undone` apart, ignores `Unspecified`, counts a report from a session that has just closed, and returns the totals in `LifecycleHooksStatus` | `reported_outcomes_are_counted_and_the_totals_reach_the_status` |
| C24 | The counters are on by default and the `tap-outcome-stats` override file turns them off and back on; what arrived while off is not counted | `the_override_file_turns_the_outcome_counters_off_and_back_on` |
| C25 | The call and its messages are in the frozen client contract (`SpeechOutcome`, `SpeechOutcomeKind`, the three new status fields) | `client_contract`, `ui_contract` |
| C26 | The settings page lists the statistics tap at the `committed` stage with its switch (on by default, written to `tap-outcome-stats`), marks no outcome as unreached, and passes the Gateway's totals to QML | `the_outcome_statistics_tap_sits_at_committed_and_the_two_outcomes_are_reached` |
| C27 | `SpeechFinal` carries the number of the decision it was recorded under (multi-engine agreement, single engine, person's confirmation); a reopened card carries 0 | `a_voice_undo_is_exported_as_a_correction_pointing_at_the_decision_its_final_carried`, `a_single_engine_utterance_carries_its_decision_number_too`, `a_reopened_card_commits_without_a_new_decision_number` |
| C28 | An `Undone` report with that number exports one `UNDONE_BY_BACKSPACE` correction pointing at the speech decision, with no text; `Settled` exports nothing | `a_voice_undo_is_exported_as_a_correction_pointing_at_the_decision_its_final_carried` |
| C29 | A number of 0, one never given out, one that names a correction or an overwritten event exports nothing (the count still goes up) | `an_undo_that_names_no_speech_decision_exports_nothing`, `only_a_retained_speech_decision_counts_as_one` |
| C30 | The frontend hands the number back with every outcome, whichever way the commit ended, and 0 when the final had none | `the_decision_number_of_the_final_goes_back_with_an_undo`, `the_decision_number_goes_back_with_a_settled_text_too_whichever_way_it_settled`, `a_final_without_a_number_reports_zero` |

Voice translation in the frontend (decision 0066 step 5; `frontends/core/tests/voice_translate.rs`, `frontends/core/tests/client.rs`, `frontends/ui/src/toolbar.rs`, `frontends/ui/src/toolbar_tests.rs`):

| ID | Requirement | Test |
| --- | --- | --- |
| C31 | The direction from the `voice-translate` setting is sent with every press and read again each time: a change affects only the next press, off, a direction that left the list and junk send nothing, and a press never fails because of it | `voice_translation_in_the_frontend_core` (the direction scenario), `close_reset_and_the_speech_calls_map_errors_and_send_their_fields`, `translate_direction::tests` |
| C32 | A translation that was asked for and did not happen (`SKIPPED`, `TIMED_OUT`, `FAILED`) is told once, as a short hint with the reason as a word; the source text was committed and nothing is committed twice; no text in the log | `voice_translation_in_the_frontend_core` (the hint scenario) |
| C33 | A translation that worked, one that was not asked for, and a status this build does not know say nothing | `voice_translation_in_the_frontend_core` (the quiet scenario) |
| C34 | The toolbar button cycles `off` and the list in its order and wraps to `off`; it writes the persistent `voice-translate` setting (not a runtime override); a direction that left the list counts as off; with no config directory nothing is written | `the_translation_button_cycles_off_then_the_list_and_writes_the_persistent_setting`, `the_cycle_follows_the_list_in_its_order_and_a_direction_that_left_it_counts_as_off`, `a_list_with_one_direction_is_a_plain_switch`, `with_no_config_directory_nothing_is_written` |
| C35 | The button is shown only when the Gateway reports translation as configured, keeps its state while the link is down, is fixed in width, and shows the direction the setting holds | `the_button_follows_the_gateway_and_does_not_flicker_when_the_link_is_down`, `the_labels_are_short_and_an_unknown_code_is_shown_as_it_is`, `the_translation_button_appears_only_when_the_gateway_has_translation_and_shows_the_direction` |
| C36 | The lifecycle page's finalizing stage has a translation group after the post-processing chain with the direction, the direction list and the hook status; the direction is the toolbar's `voice-translate` setting, off by default, and a direction outside the list is refused with a reason and writes nothing; cutting the list so the current direction leaves it is saved and says the direction now counts as off | `the_translation_rows_sit_after_the_post_processing_chain_at_the_finalizing_stage`, `the_direction_is_the_toolbars_setting_off_by_default_and_a_direction_outside_the_list_is_refused` |
| C37 | The status row says whether the Gateway has translation (unknown without an answer, not configured, configured but not connected, on) and shows the four counters; no text is shown or recorded | `the_translation_status_row_tells_whether_the_gateway_has_it_and_what_became_of_the_utterances` |
| C38 | The translation group renders in the window at every screen size without anything elided or cut off, and the finalizing view stays bounded with very long vocabulary lists | `the_settings_window_renders_every_page_and_an_edit_writes_the_files` (container) |

Not covered by an automated test: the phase 2 gate in the ADR (zero false mismatches over a manual matrix of at least three real applications) and the real-application measurement of caret events after our own commit. Both need a desktop session with real applications.

### LC Pinyin lifecycle (decision 0071; `frontends/core/tests/pinyin_lifecycle.rs`, `crates/pinshuo-chain/src/pinyin.rs`, `gateway/tests/client_status.rs`)

One lifecycle is one commit attempt: it starts with the first letter and ends in exactly one outcome (`Cancelled`, `Lost`, `Failed` before a commit; `Undone`, `Settled` after). No test prints letters or text; the log lines carry names only.

| ID | Requirement | Test |
| --- | --- | --- |
| LC1 | The first letter starts a `Composing` lifecycle; a commit moves it to `Committed` (a Backspace would still undo it); with no letters left there is no composition lifecycle | `lc1_a_commit_goes_composing_committed` |
| LC2 | A partial commit leaves a new `Composing` lifecycle for the letters that are left; the next key ends the first commit `Settled` and the second input goes on | `lc2_a_partial_commit_starts_the_next_lifecycle_for_the_letters_left` |
| LC3 | A composition that is gone without a commit (Esc, backspace to nothing) ends `Cancelled`, and nothing is reported to the Gateway | `lc3_a_composition_that_is_gone_without_a_commit_is_cancelled` |
| LC4 | Backspace as the first key after a commit ends it `Undone`, sends the retract flag once, is still handed to the application, and is not reported a second time | `lc4_backspace_as_the_first_key_after_a_commit_is_undone_and_is_not_reported_twice`, and `retract_flag_is_sent_only_for_the_immediate_backspace` in `retract_commit.rs` (unchanged) |
| LC5 | Any other key after a commit ends it `Settled`, reported once as `PINYIN_SETTLED`; a later Backspace is not a retract and nothing is reported twice | `lc5_any_other_key_leaves_the_text_in_place_and_is_reported_once`, `another_key_between_the_commit_and_backspace_closes_the_window` in `retract_commit.rs` (unchanged) |
| LC6 | The five-second window running out ends a commit `Settled` (one timer, reported once); a Backspace after it sends no retract; a second ending changes nothing | `lc6_the_window_running_out_settles_a_commit_and_a_later_backspace_is_not_a_retract` |
| LC7 | An application reset while composing ends it `Lost`; focus leaving right after a commit ends the commit `Settled` and still reports it | `lc7_a_reset_or_focus_leaving_ends_a_composition_lost_and_a_commit_settled` |
| LC8 | A failed call ends the composition `Failed` | `lc8_a_failed_call_ends_the_composition_failed` |
| LC9 | A commit in a sensitive field keeps its lifecycle but is never reported, not even as a count | `lc9_a_commit_in_a_sensitive_field_is_never_reported` |
| LC10 | A caret event does not end the window, so the lexicon rollback of ADR 0037 item 15 is still armed in an application that reports a caret move after our own commit | `lc10_a_caret_event_does_not_end_the_window_so_the_lexicon_rollback_still_arms` |
| LC11 | A composition the Gateway lost (`composition_lost` in a reply) ends `Lost` | `lc11_a_composition_the_gateway_lost_ends_lost` |
| LC12 | The lifecycle log lines carry stage and outcome names only, never text or letters | `lc12_the_lifecycle_log_lines_carry_names_only` |
| LC13 | The table: `Composing` goes to `Committed` and nothing goes back or stays; `Composing` allows `Cancelled`, `Lost`, `Failed`; `Committed` allows `Undone`, `Settled`; every input has exactly one outcome; a move the table forbids changes nothing | `crates/pinshuo-chain/src/pinyin.rs` unit tests (`the_outcomes_each_stage_allows`, `an_input_has_exactly_one_outcome`, `a_move_the_table_forbids_changes_nothing`, and the others there) |
| LC14 | The Gateway counts pinyin `Settled` (reported) and `Undone` (the retract flag) apart from voice, and the totals reach the status | `pinyin_outcomes_are_counted_apart_from_voice_and_reach_the_status` |
| LC15 | The `tap-outcome-stats` file switches the pinyin counters off with the voice ones; the `tap-decision-log` file switches the pinyin decisions off and back on | `the_override_file_that_turns_voice_counters_off_turns_the_pinyin_ones_off_too`, `the_decision_log_override_file_switches_the_pinyin_decisions_off_and_back_on` |
| LC16 | Moving the pinyin decision log behind the tap edges changed nothing it exports: the decision and its Backspace correction, once each, nothing in a sensitive field | the existing export tests in `client_multi_pinyin.rs` (`backspace_right_after_the_commit_records_one_correction`, the sensitive-field test, and the others there), unchanged |
| LC17 | The wire: `SPEECH_OUTCOME_KIND_PINYIN_SETTLED = 3` is frozen, and the two new status fields round-trip through the UI protocol | `client_contract.rs` (`FROZEN_ENUM_VALUES`), `ui_contract.rs` |
| LC18 | The settings page's pinyin page is a timeline like the voice one: stages `composing`, `committed` with the taps (decision export, outcome statistics) hanging on the commit, endings `cancelled`, `lost`, `failed`, `undone`, `settled`; every settings row sits at a position of the timeline, picking one shows only its rows; the two taps are the voice settings under other row keys (one file, either row changes both); no text; the two pinyin totals reach the page apart from the voice ones | `the_pinyin_lifecycle_is_described_beside_the_voice_one_and_its_totals_reach_qml`, `the_pinyin_tap_rows_are_the_voice_taps_under_other_keys`, and the pinyin steps of the settings snapshot test (`frontends/ui/src/settings_panel.rs`, container only) |
| LC19 | In the real fcitx5 (container): Backspace as the first key after a commit reaches the application and tells the Gateway once (`PinyinReset` with `retract=1`), is not also reported settled, and a second Backspace retracts nothing | fcitx5 scenario `commit-backspace` (`frontends/fcitx5/tests/pinyin-harness.cpp`) |
| LC20 | In the real fcitx5 (container): another key after a commit reports it settled once; a commit left alone is reported settled when its five-second window runs out, and a Backspace after that retracts nothing | fcitx5 scenario `commit-settle` |

### F Fusion and the shaping stage (ADR 0072, Proposed; `gateway/src/frontend/pinyin_merge.rs`, `context.rs`, `lexicon_correct.rs`, `gateway/tests/client_multi_pinyin.rs`)

The pipeline per keystroke is `fuse` (S1, the strategy), then the shaping steps S2 personal view and injection, S3 rerank (context and personal signals), S4 whole-sentence correction, then S5 truncate. **No row below has a test yet;** the "Test" column says what is planned. The switches can come from the settings files or from `gateway.toml` (ADR 0072 item 7); the tests below set them the way the Gateway reads them. Rows `F1` to `F3` also bind the existing code: they are checked against `M9`, `M12`, `M18` and `P1` to `P8` before any strategy is added.

| ID | Requirement | Test |
| --- | --- | --- |
| F1 | **The first place across steps.** For every strategy and every combination of the switches (personal lexicon on or off, injection `off`/`full`/`prefix`, sentence correction on or off, context rerank on or off: `pinyin-lexicon`, `pinyin-lexicon-inject`, `pinyin-lexicon-correct`, `pinyin-context-rerank`), the candidate that S1 puts first is replaced at the first place only by a candidate of the same group that has a context bonus of at least `MIN_BONUS` and a higher total bonus, or a personal score of at least `lexicon_first_threshold`. A personal score below the threshold, an injected candidate below it, and a correction whose lexicon score is below it never change what Space commits. Both places that enforce the rule are covered: `rerank_with` (reordering, injected candidates) and `lexicon_correct::apply` (a correction replacing its original). Random candidate lists and lexicons, all switch combinations, with a counter that fails the test if the generated cases never reach the replacing branch | Planned: a property test in `gateway/src/frontend/pinyin_multi.rs` that calls `fuse` with each combination and compares position 0 with the output of S1 alone; mutation check: lower the correction threshold in `lexicon_correct::apply` and the test must fail |
| F2 | Default unchanged: with `pinyin-fusion` unset (strategy `coverage-majority`) and every switch at its default, the output of `fuse` is byte for byte what it was before ADR 0072, on the corpora of the existing tests | Partly done (step 1): `the_default_strategy_is_the_recorded_coverage_majority_output` in `pinyin_merge.rs` pins `merge` and `FusionStrategy::default()` to an output recorded before the strategy type existed (the three-engine `nihaoshijie` example of ADR 0018: text, letters consumed, sources). The existing tests pass unchanged (gateway lib 349 before, 351 after with the two new ones; `client_multi_pinyin` 73 and `client_pinyin` 58, same before and after). **Not done:** a recorded pair for the whole `fuse` with the personal lexicon and context rerank on |
| F3 | Every strategy returns each candidate with its `sources` and its `consumed` intact: nothing duplicated or lost except by the cap, a candidate's sources are lanes that really gave it with the right index in that lane's table, so selection on the source backend and the replay of the remaining letters still line up (ADR 0009 item 6) | Planned: a unit test over all strategies in `pinyin_merge.rs`; an end-to-end partial selection per strategy in `client_multi_pinyin.rs` |
| F4 | The order is fixed: a test that records the order in which S1 to S5 run and fails if it differs, and that S2 to S4 see only the output of the step before them. A step whose switch is off is skipped and the order of the others does not change | Planned: a step-trace test around `fuse` |
| F5 | Switches do not enable a step whose input another switch removed: `pinyin-lexicon` off removes injection, the personal signal in S3 and the correction, whatever the injection and correction settings say; `pinyin-context-rerank` off leaves the personal signal working through the same `rerank_with`; with every switch off the result is the S1 output cut to three pages | Planned: a table-driven test over the switch combinations |
| F6 | A strategy's first place is predictable: `anchor` gives the first item of the highest-priority lane still in composition; `rrf` and `majority` give the same first place for the same inputs on every run (no dependence on hash order or timing); a tie is broken by lane priority and then by rank | Planned: unit tests per strategy in `pinyin_merge.rs` |
| F7 | A strategy or switch change takes effect at the next composition, not in the middle of one: a composition that started under `anchor` keeps `anchor` until it ends, even if the setting changes after its third keystroke; its snapshot numbers keep increasing | Planned: a case in `client_multi_pinyin.rs` that changes the setting mid-composition |
| F8 | Privacy: a log line about the strategy or the switches carries the strategy id and the switch states only, never letters, candidates or text (add a log line that prints a candidate and this test must fail) | Planned: next to `lc12_the_lifecycle_log_lines_carry_names_only` and `logs_never_contain_learned_text_or_letters` |
| F9 | Settings files and the command line: each of the five settings (`pinyin-fusion`, `pinyin-lexicon`, `pinyin-lexicon-inject`, `pinyin-lexicon-correct`, `pinyin-context-rerank`) is listed by `pinshuo config list --json` with its choices and default, set and read back by `config set` and `config get`, and an invalid value is refused and leaves the file as it was. In the Gateway a valid file wins over `gateway.toml`, a missing, empty or invalid file defers to `gateway.toml` (and for `pinyin-fusion` to `coverage-majority`), and `pinyin-lexicon = off` stops the lexicon being read, written to and applied without closing it | Planned: `cargo test -p pinshuo-config -p pinshuo-cli` (round trip, with `--config-dir` in a temp directory); a Gateway test in `client_multi_pinyin.rs` for the precedence; `skills/pinshuo/references/settings.md` regenerated and equal to `config list --json` |
| F10 | Settings page: the pinyin page shows the strategy choice and the switches in the order of the pipeline, marks the current values from the files, writes the same files the command line writes, and says the settings have no effect with a single pinyin backend. Changing one takes effect at the next composition (`F7`) | Planned: unit tests in `frontends/ui/src/settings_panel.rs` and a snapshot test of the new group, as for the profile group (ADR 0039); not tried on a real desktop |

### D Double pinyin (ADR 0063)

Double pinyin (flypy first) is a separate input path. **Update 2026-12-20:** the scheme crate (`crates/pinshuo-scheme`) and the frontend chunker (`keys.rs`, `SegmentedInput::with_keys`) were deleted together with panel input (decision 0046), because nothing in the product called them; rows that name "Crate" tests below describe tests that no longer exist and stay as the record of what the evaluation expects. The default is full pinyin. The engine, Gateway and user setting are planned. Each row says what exists. "Measured" means the offline evaluation in `tools/double-pinyin-eval/` (results in `docs/research/double-pinyin-eval.md`) already checks the fact; it is not an automated test. "Crate" means a test of the scheme table and parser, not of the engine.

| ID | Requirement | Test |
| --- | --- | --- |
| D1 | For every dictionary syllable of the scheme, the keys that type it show the scheme's displayed pinyin in the pre-edit. Known exceptions are listed by name (flypy: `hng`, `hm`, which the engine shows as typed while the schema model shows `hneng`, `hian`). Also, `ng` and `lo` have no keys that type them as themselves (their keys show `neng`, `luo`) | Crate, existing: `crates/pinshuo-scheme/tests/fixture.rs` (`every_dictionary_syllable_round_trips_except_the_listed_ones`, `schema_column_differs_from_shown_only_where_the_engine_was_measured`). Measured: 417 of 419 match (`run_eval.py` key table). Planned: a backend test with real librime in `backends/wanxiang/tests/` |
| D2 | The pre-edit of a double-pinyin composition is expanded pinyin with apostrophes, not keystrokes. Any code that counts letters or keystrokes (frontend segmenter, probe checks, Gateway) must take the keystroke count from the scheme, never from the pre-edit | Planned: a path-aware probe profile (`tools/pinshuo-probe`), with P3 kept for full pinyin only |
| D3 | A candidate reports how many keystrokes it consumed, so the frontend can tell which keys are left. Today no candidate reports this for either scheme (`consumed_lens` is empty) | Planned, pending the contract decision (ADR 0063 item 3). Measured: empty for all candidates |
| D4 | After a partial selection, the rest of the composition is rebuilt from the keystrokes not yet consumed, not from the expanded pre-edit. The remaining pre-edit and candidates equal those of typing the remaining keys into a fresh session | Tests: `backends/wanxiang/tests/real_rime_double.rs` (real librime, one partial selection, compared with a fresh session) and the keystroke-replay unit tests in `backends/wanxiang/src/engine.rs`. Measured (eval, real librime, 45 sentences): before the fix 0 of 45 remainder pre-edits correct, after 45 of 45; remainder top-1 20 of 45 after, the same as full pinyin. Full pinyin unchanged (45 of 45). Corpus-level automation is still the eval, not a test |
| D5 | Zero-initial syllables are typed with the scheme's codes (flypy: `aa`, `oo`, `ee`, `ad`, `aj`, `ah`, `ac`, `ew`, `ef`, `eg`, `er`, `oz`). The literal `ang` and `eng` are not single syllables in the double path | Crate, existing: `fixture.rs::zero_initial_codes_are_the_twelve_measured_ones`, and `lib.rs` `zero_initial_codes_and_their_displays`, `full_spellings_are_not_codes`. Measured: ranks in `docs/research/double-pinyin-eval.md` section 2. Planned: a real-librime test for the code forms |
| D6 | An explicit apostrophe typed in double mode separates syllables and gives the same result as without it. The panel path ignores `'` | Crate, existing: `crates/pinshuo-scheme/src/lib.rs` `apostrophe_separates_and_is_kept_in_the_display` (the parser shows the apostrophe once; `nihc` and `ni'hc` both display `ni'hao`). Measured: same results on 45 sentences. Planned: backend test. Panel path already tested for full pinyin: `non_letters_are_ignored_and_case_is_folded` (`frontends/core/src/segments.rs`, existing) |
| D7 | A double-pinyin backend does not declare `pinyin`, so full-pinyin routing never picks it up | Planned: declaration validator test in `crates/pinshuo-proto` (ADR 0063 item 2) |
| D8 | Accuracy on the synthetic corpus (top-1 and top-5, sentences and words) is reported against full pinyin on the same text. A regression threshold is not set; setting one is the owner's decision | Measured: `run_eval.py` (P0). Planned: automate with a recorded baseline |
| D9 | Eval output keeps user-facing text out of logs and the repository: stdout prints counts only, and `details.jsonl` stays in a scratch directory | Measured: `run_eval.py` stdout is counts only; the README says where results go. Planned: an automated check |
| D10 | The scheme table equals the table generated from the Rime schema file: 419 dictionary syllables, 417 key sequences, each key sequence showing one pinyin, both ways | Crate, existing: `fixture.rs::table_agrees_with_the_fixture_both_ways`, `fixture_has_the_expected_shape`. The fixture is written by `tools/double-pinyin-eval/gen_scheme_fixture.py`, and regenerating it reproduces the checked-in files byte for byte (checked 2026-12-19) |
| D11 | The keystroke parser: complete syllables, a half-typed last key (`nih` shows `ni'h`), a key pair that is not a code (`bq`), an apostrophe, codes of one and three keys (`m`, `hng`), and no panic or lost key on arbitrary input | Crate, existing: unit tests in `crates/pinshuo-scheme/src/lib.rs`; `tests/fuzz.rs` (seeded generator, 3000 random inputs per seed and 1000 random code sequences; checks that the pieces cover the input exactly) |
| D12 | With `KeyScheme::Double(flypy)`, a sentence typed as keystrokes is chunked into the same characters as the same sentence typed as full pinyin (the fake engine answers from the expanded letters) | Crate, existing: `frontends/core/src/segments.rs` `flypy_keys_chunk_the_sentence_into_the_same_characters_as_full_pinyin`. Planned: a backend test with real librime (D4 blocker for the rebuild) (retired 2026-12-20: the segment engine and `keys.rs` were removed) |
| D13 | In double mode, the split of a segment's letters, the alignment with its Han text, and the spaced display use keystroke codes: a half-typed last key stays in the segment (`nih` shows `ni h`), and a complete sentence keeps its segments | Crate, existing: `frontends/core/src/keys.rs` unit tests (sentence split, half-typed tail, invalid tail, alignment, full pinyin unchanged, spaced display); `segments.rs` `a_half_typed_last_syllable_keeps_the_segment_as_one_block`, `backspace_removes_one_key_and_the_segment_shows_the_rest_spaced` (retired 2026-12-20: the segment engine and `keys.rs` were removed) |
| D14 | Ctrl+arrow segment jumps work on double-pinyin segments as on full pinyin | Crate, existing: `frontends/core/src/segments.rs` `ctrl_arrow_segment_jumps_work_on_double_pinyin_segments` (retired 2026-12-20: the segment engine and `keys.rs` were removed) |
| D15 | The default scheme is full pinyin: the existing frontend tests pass unchanged, and no user setting selects double pinyin | Crate, existing: the whole `frontends/core` test suite (`cargo test -p pinshuo-frontend-core`). Not yet: a setting and its test (P3) |
| D16 | A double-pinyin backend reports ready only after its scheme passes the built-in check (a canary, see `backends/wanxiang/README.md`); a scheme that fails to build is not reported ready. A scheme with no canary is logged as not verified | Tests: `backends/wanxiang/tests/real_rime_canary.rs` (real librime, a scheme with no dictionary fails the check) and `known_schemas_are_checked_and_double_pinyin_replays_keystrokes` in `backends/wanxiang/src/main.rs`. Not measured on the owner's data (the live directory is not read for this work); the eval's upstream-data run passes the flypy check |

## Mutation checks

These tests were checked after being written, by deliberately breaking the code under test, to confirm they catch the breakage:

- State machine: 7 kinds of edits (not clearing old results after an edit, not checking the revision number, not comparing snapshots, Delete at the end of a segment not merging segments, Enter losing the last segment, deleting a segment empty not cancelling the request, a locked candidate being overwritten): all caught.
- Key layer: KP_Enter not committing, digit 0 handed back to the application, backspace on an empty composition swallowed, Esc turned into a commit, Ctrl+Home passed through: 5 kinds, all caught.
- Engine layer: backspace undoing a selection instead of deleting a letter, old snapshots also selectable, Enter losing the last letter: 3 caught; "Esc does not clear selections" was not caught, and it is an equivalent mutation (the backend commits the partial selection on the spot, so the selected list in the simulated input method is always empty when the engine is used).
- Gateway: digit-key row numbers misaligned, a fake backend not refreshing candidates on backspace (this one was missed at first, because randomly typed pinyin almost never matched the dictionary; after changing the test to stick to one word and type it letter by letter, with a coverage counter, it was caught).
- Pinyin lifecycle (decision 0071): not reporting `PINYIN_SETTLED` (4 of the 12 frontend tests failed), a caret event ending the window (LC10), a sensitive commit reported (LC9), no timer for the window (LC6): all caught, each by the test that names it.
- Reranking: group boundary ignoring ASCII, weak signals also taking part in sorting, reversed order on ties, reranking dropping a candidate: all 4 caught.

## Problems found by the tests and fixed

1. **(Retired with panel input, 2026-12-20.) A segment of more than 64 letters blocked the background queue.** For an over-long `PinyinResolve`, the Gateway returned `INVALID_REQUEST`; the frontend's resolver treated this error as "the event stream is not registered yet" and retried 20 times (about one second). Each extra letter blocked for another second, and other segments and cancel requests on the same queue were held up. Fix: in `frontends/core/src/segment_resolver.rs`, a segment longer than `MAX_RESOLVE_LETTERS` (64) sends no request.
   The product behaviour was not changed: an over-long segment still only shows letters and is not resolved. Whether to split automatically at 64 letters is a product decision, see below.
2. **The backend's TCP server did not disable Nagle.** Once a composition exceeded a few hundred letters, every key took an extra 20-plus milliseconds (the 1000-letter test against the fake backend took over 60 seconds; a few seconds with it disabled).
   The Gateway's own listener and its backend connections had long had `TCP_NODELAY` disabled (see the notes in `gateway/src/frontend/transport.rs` and `gateway/src/backend.rs`), but the TCP listeners of the fake backend (`backends/fake/src/server.rs`) and the Wanxiang backend (`backends/wanxiang/src/server.rs`) did not. Now added.
   Backends connected over a Unix socket were not affected.
3. The fake Gateway used by the tests (`frontends/core/tests/common/fake_gateway.rs`) now validates resolution request letters the same way the real Gateway does (1 to 64 letters, a–z); otherwise item 1 above could never be hit in tests.

## Not yet covered

- **Pinyin lifecycle in the adapters (decision 0071).** fcitx5 has it end to end (LC19, LC20, against the fake Gateway, which now records `retract=1` and `SpeechOutcome` kinds). IBus and TSF have no scenario that commits and then presses Backspace; they share the frontend core, which the LC1 to LC12 tests cover. The real caret-event behaviour of applications after our own commit (LC10) is a design reason and has not been measured. The settings page block is checked by a metadata test and a rendered snapshot (looked at by eye, not compared).
- **Real librime.** `backends/wanxiang/tests/real_rime*.rs` needs librime-devel, which the host does not have. This round they were not run in the container, and were not extended.
  The engine-layer model tests use `MockIme`, which reproduces librime's session semantics, but how long input and random sequences behave on real librime (for example the number of candidates and the time taken for very long pinyin) has not been verified.
- **End to end at the input method adapter layer.** In the IBus, fcitx5 and TSF scenario tests, backspace, Enter, Esc and long input are still rare (IBus has only one pinyin scenario, and the TSF proxy tests have none). The mapping from framework keysyms to core keys is not guarded by a key matrix.
- **The frontend on the synchronous path.** `PinyinController` on the synchronous path (the default path) uses a scripted fake Gateway, which tests routing, not results; results are guarded indirectly by G3 at the Gateway layer.
- **Random comparison for the multi-pinyin backend path.** `client_multi_pinyin.rs` is still example-style tests. Combinations of multi-backend merging and eviction of slow backends are not compared under random sequences.
- **TCP listener in `backends/asr`.** It also does not disable Nagle (`backends/asr/src/main.rs`). This round it was not changed: the voice path is not a per-key request, so the impact is small, and no test has measured it. Whether to change it will be decided once there is latency data from the voice side.
- **Product decision (moot since 2026-12-20, panel input was removed):** in streaming segmented input, when one segment exceeds 64 letters, should it split automatically and tell the user, or keep the current behaviour (show letters only)? Streaming mode can currently only be turned on in code (`PinyinController::set_streaming`), and the adapter layer does not use it yet, so this issue currently affects only frontends with streaming turned on.
- **Double pinyin (section D).** No D test exists yet. The offline evaluation measures several facts (D1, D4 to D6, D8, D9), but it is a script run by hand, not an automated test.
- **Tier 2 and 3 predictions** (the downstream backends and the local language model that decision 0022 defers) have no tests, because they are not implemented.

## Measured long input on the backends (2026-12-10, backends running on this machine)

> Retired 2026-12-20: `PinyinResolve`, `pinyin_segment_deadline_ms` and `long_resolve_probe` were removed together with panel input (decision 0046). The numbers below are kept as measurements; the per-key table and `long_input_probe` still apply.

Both probes are in `gateway/examples/`: `long_input_probe` connects directly to the backend socket and types the same 190-letter test sentence key by key, measuring the time per key and the top candidate; `long_resolve_probe` sends `PinyinResolve` through the Gateway, measuring the time to the first result, the time until all have returned, and whether each path was abandoned. Streaming segment resolution is "reset, replay the whole segment key by key, read the candidates", so the resolution time for a segment of n letters is roughly the sum of the n per-key times. Machine load during measurement was about 4; the numbers are only a rough guide.

| Backend | p50 per key | Pre-edit limit | Beyond the limit |
| --- | --- | --- | --- |
| doubao | 5 to 7 ms | 64 | Candidates stop at 64 letters; the letters after are swallowed |
| wanxiang | 48 ms | none (tested to 190) | Normal, but the cost per key does not fall with length |
| sogou | 19 to 39 ms | 63 | From the 64th letter only the raw letters remain as a single candidate; no more conversion |
| xunfei | 24 ms | 60 | Letters after are swallowed |
| qqpinyin | 16 to 21 ms | 64 | Letters after are swallowed |
| baidu | 15 ms | 63 | Every key after that takes a fixed 600 ms (the backend waits for a change that never comes); 190 letters take 76 seconds |
| wetype | 7 ms | 60 | Letters after are swallowed; some rounds show a 170 ms spike after 128 letters |

Through the Gateway's `PinyinResolve` (default 7 backends, `pinyin_segment_deadline_ms` = 600):

| Letters | Backends still present |
| --- | --- |
| 8 | all 7 |
| 16 | wanxiang and sogou abandoned; 5 left |
| 24 | xunfei also gone; 4 left |
| 32 | qqpinyin also gone; 3 left |
| 40 to 56 | baidu also gone; 2 left (doubao, wetype) |
| 64 | only doubao left; 2 candidates |

Conclusion: 64 is not a bottleneck of each backend on its own (their own limits are 60 to 64, and relaxing the limits of backends other than wanxiang would not help). What actually limits multi-backend fusion is "replay of the whole segment × the 600 ms deadline": once a segment is longer than about 16 letters, fusion starts to lose backends.

### After incremental append (same day, 7 pinyin backends on this machine, typed letter by letter)

`long_resolve_probe --typing`: the same segment, one more letter each time, waiting for the previous `done` before sending the next. The old Gateway (whole-segment replay) and the new Gateway (incremental append) each ran 2 rounds:

| Letters | Old: backends still present | New: backends still present | New: all returned |
| --- | --- | --- | --- |
| 8 | 2 to 6 | 7 | about 150 ms |
| 16 | 2 to 5 | 7 | about 150 ms |
| 32 | 3 | 7 | about 150 ms |
| 48 | 2 | 7 | about 150 ms |
| 56 | 2 | 7 | about 170 ms |
| 64 | 1 (only doubao) | 4 | 600 ms |

At 64 letters, `xunfei`, `wetype` (pre-edit limit 60) and `baidu` (63) swallow letters themselves, so the pre-edit no longer matches and they still drop out; this is the backend's own limit, not the deadline.
The first result arrives in about 10 ms (previously 80 to 520 ms): the anchoring backend arrives first, and the others merge in within 150 ms.
In one measurement, `doubao` was abandoned in the first round at 8 to 32 letters; over 20-plus reruns it did not recur, and the cause has not been found (possibly it was busy with voice at the time).

Corresponding tests (`gateway/tests/client_multi_pinyin.rs`): typing one word letter by letter, each backend receives only 5 keys (whole-segment replay would send 15); the incremental result equals a fresh whole-segment replay item by item; replay happens after middle edits, letter deletion, session switches and aborted tasks; a composition kept while idle, cancelled, or after the session is closed is released; a synchronous key is not blocked by a kept composition; a random sequence of 60 edit steps (append, delete from the end, insert in the middle, replace the whole segment, change segments, insertion from another session) is compared at each step with whole-segment replay on a fresh backend, and asserts that both incremental and replay actually happened.
Deliberately broken checks: not checking the prefix, not releasing before a synchronous key, not resetting the previous owner, not releasing when idle, not releasing on cancel, not releasing when the session closes: all 6 caught.
"Keys in flight are not marked uncertain" was not caught: the fake backend's delay happens before processing, so an abort always lands on the "key not yet applied" side, and it cannot produce the state "key applied but reply not received". So this protection has no test guarding it.
