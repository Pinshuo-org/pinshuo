# 0072 Pinyin candidate pipeline: the fusion strategy is chosen, the shaping steps after it keep a fixed order and each gets a switch

Status: Accepted (2026-12-21), steps 1 to 3 implemented (the Gateway, the command line, the settings page), `weighted` and its weights setting added later the same day (step 5); the offline scores (step 4) partly done. From the owner's request that the way pinyin engines are fused become a strategy the user can choose, placed before the stage hooks, and from the follow-up question whether personal lexicon injection, context reranking and the like are one inseparable system. The owner also decided where the settings live (the section "Decided by the owner"). It builds on ADR 0009 and 0018 (fusion), 0022 (context rerank), 0037, 0042 and 0044 (personal lexicon), 0039 (engine profiles), 0064 and 0071 (lifecycle and hooks) and changes none of them until its steps are done.

## Context

Every keystroke in a multi-backend pinyin composition goes through `fuse()` in `gateway/src/frontend/pinyin_multi.rs`:

1. `merge()` (`pinyin_merge.rs`) fuses the lists of the lanes. The rule is fixed in code: ADR 0018's sort key and first-place anchoring.
2. `personal_view()` scores candidates against the personal lexicon and may inject words the engines did not give (ADR 0037).
3. `rerank_with()` (`context.rs`) reorders inside groups from the context signal and the personal signal (ADR 0022, 0037).
4. `lexicon_correct::apply()` adds the lexicon spelling of a whole-sentence candidate (ADR 0044).
5. `truncate_keeping_injected()` cuts to `MERGED_PAGES × PAGE_SIZE`.

What the user can choose today: which engines take part (ADR 0025, 0039). Not how their answers are fused. The four later switches exist, but only in `gateway.toml` (`lexicon`, `lexicon_inject`, `lexicon_correct`, `context_rerank`), not as settings files and not on the settings page.

Two questions came up:

- Where does a fusion strategy sit? ADR 0071 gave pinyin one `Composing` stage and said the lanes of several backends live inside it. A lifecycle stage is entered once per commit attempt; fusion runs on every keystroke, many times per stage. So it is not a `PinyinStage`.
- Are the shaping steps one inseparable system? Reading the code: the steps are separate functions and already optional (`rerank_with` takes `Option<&Context>` and `Option<&PersonalView>`, and with both `None` it is byte for byte the old fusion). What does bind them is (a) a data dependency, each reads what the one before produced, and (b) one safety rule about the first place, which is written in two places (below).

## Decision

1. **The pipeline is an ordered list of steps inside `Composing`, not new lifecycle stages.** `PinyinStage` and the `PinyinLifecycle` table of ADR 0071 do not change.

   ```text
   S0 collect   each lane answers (ADR 0009 item 5; unchanged)
   S1 fuse      the fusion strategy            <- chosen by the user
   S2 personal  personal view: score, inject   <- switch group "personal lexicon"
   S3 rerank    context signal + personal signal, inside groups
   S4 correct   whole-sentence lexicon spelling <- switch group "personal lexicon"
   S5 truncate  keep injected candidates, cut to three pages
   ```

   S2 to S4 are the candidate-shaping steps that act as candidate hooks today. The strategy comes first, so every shaping step sees the strategy's output and nothing else.
2. **The order is fixed and is not a setting.** S2 and S4 read `sources` and `consumed` that S1 produced; S4 reads whole-sentence candidates that exist only after S1, and reads the first place as S3 left it; the first-place rule (item 5) is only checkable if S1 comes before everything that may change the first place. A user-reorderable list would put that rule in the hands of every combination and could not be tested. The steps may be switched on and off; they may not be moved.
3. **S1 is a choice from a built-in list, default unchanged.** A strategy is a pure, synchronous function with the signature of today's `merge(lists, total, limit) -> Vec<Merged>`. Setting `pinyin-fusion`, default `coverage-majority` (exactly the ADR 0018 rule, so no setting means no change). Built in at first: `coverage-majority`, `rrf` (ADR 0009 as written), `anchor` (the main engine's order, others only fill and de-duplicate), `majority` (by how many engines gave it). `weighted` (RRF with per-engine weights) is **not** in the first set: the Gateway passes weight 1 for every engine, so today it would be `rrf` under another name. It comes with its own setting for the weights (a list of `engine=number`), as a later step. The list is closed: the owner asked for built-in strategies; user-supplied code would need the deadline and panic rules of ADR 0064 and is a separate record.

   Every strategy must:
   - return each candidate with its `sources` and its `consumed`, because selection on the source backend and the replay of the remaining letters (ADR 0009 item 6) depend on them;
   - give a first place that is predictable, because Space commits it;
   - not decide which lanes take part (the engine profile does, ADR 0039) and not wait for anything.
4. **Each shaping step has its own switch.** Each switch is a settings file (item 7) and the `gateway.toml` key it already has stays as the fallback.

   | Step | Settings file (new) | `gateway.toml` fallback | Note |
   | --- | --- | --- | --- |
   | S1 | `pinyin-fusion` | none; built-in default `coverage-majority` | one of the built-in strategies |
   | S2 | `pinyin-lexicon` (`on`, `off`) | `lexicon` | master: off means the lexicon is neither read, written to nor applied (ADR 0042), which also removes the personal part of S3 and all of S4 |
   | S2 | `pinyin-lexicon-inject` (`off`, `full`, `prefix`) | `lexicon_inject` | |
   | S3 context | `pinyin-context-rerank` (`on`, `off`) | `context_rerank` | off: the context signal is not computed; the personal signal still goes through the same `rerank_with` |
   | S3 personal | follows S2 | | no separate switch: the score S3 uses is the score S2 computed |
   | S4 | `pinyin-lexicon-correct` (`on`, `off`) | `lexicon_correct` | needs the lexicon on |
   | S5 | none | | always on |

   "Personal lexicon" is one group: the master switch decides whether S2, the personal part of S3 and S4 exist at all, and inside it injection and correction are separate. No switch can enable a step whose input another switch removed. The context switch is independent of the lexicon group. The file names were fixed when step 2 landed.
5. **One rule spans the steps and is not switchable: the first place.** For any combination of switches, the candidate that S1 puts first can be replaced at the first place only by a candidate in the same group that has either a context bonus of at least `MIN_BONUS` and a higher total bonus, or a personal score of at least `lexicon_first_threshold` (`rerank_with`, `context.rs`; ADR 0037). A weaker signal may move later positions and never changes what Space commits. Today this is enforced in two places: `rerank_with` for reordering and injected candidates, and `lexicon_correct::apply` for a correction that replaces its original ("only when the lexicon score is not below the top-position threshold", ADR 0044). The rule belongs to the whole shaping stage, so a new step or a new strategy cannot be added without being held to it, and it has its own requirement (`F1` in `docs/testing/pinyin-input-requirements.md`).
6. **Changes take effect at the next composition.** A fusion strategy or a switch is read when a composition starts and kept until it ends, so one composition never mixes two rules and the snapshot numbers of ADR 0009 item 7 stay consistent.
7. **The five settings are files in the config directory, shown on the settings page and set by the command line.** They follow ADR 0069: the page and `pinshuo config` write the same files (`crates/pinshuo-config/src/settings.rs`, each a `Setting` with a `Kind::Choice`), the Gateway reads them through `settings_dir` when a composition starts (item 6), a valid file wins, a missing, empty or invalid one defers to `gateway.toml`, and for `pinyin-fusion` to the built-in default. A file never opens or closes the lexicon itself (the lock and the file are taken at startup, ADR 0042 item 3); `pinyin-lexicon = off` only stops it being read, written to and applied. The strategy and the lexicon steps act only on the multi-backend path (ADR 0042 item 2); with a single backend the settings are accepted and have no effect, and the page says so.
   - **Command line:** nothing new to build in `tools/pinshuo-cli`. `pinshuo config list|get|set` already takes every `Setting`, refuses an invalid value without touching the file, and `config list --json` gives the choices (`coverage-majority`, `rrf`, `anchor`, `majority`) for the skill reference `skills/pinshuo/references/settings.md`, which is regenerated from it. The CLI test is the round trip in `F9`.
   - **Settings page:** on the pinyin page, in a new group after the engine profiles of ADR 0039, "候选整理" (candidate shaping): the strategy as a list of choices with one sentence each, then the switches in the order of the pipeline (personal lexicon with its two sub-rows, context rerank). The text is Chinese like the rest of the panel (`frontends/ui/qml/SettingsPanel.qml`, `src/settings_panel.rs`). Snapshot tests as for the profile group.
8. **Logs and records carry names only.** The chosen strategy id and the switch states may go into a log line and into the status; letters, candidates and text never do (same rule as ADR 0071). Whether the decision log records the strategy id so that the records center can compare strategies is not decided here.

## Consequences

- Given up:
  - A user-orderable pipeline (item 2) and user-supplied strategies (item 3).
  - `weighted` in the first release (item 3); added in step 5.
  - A per-step switch for the personal score inside S3 (item 4): turning it off while keeping injection would mean scoring twice or carrying a half-view between steps.
- Costs:
  - The first-place rule lives in two functions today; until they share one check, a change to one can drift from the other. The cross-step requirement is the guard (`F1`).
  - Four strategies on a closed list (five with `weighted`) means the list has to be kept honest: each needs an offline score on the fusion experiment of `Pinshuo.Docs` (`experiments/fusion-eval/`), the same way the profile numbers of ADR 0039 item 4 are, and the same caveat: synthetic public corpus, not online data.
- Checked in the code (2026-12-21): `lexicon_correct::apply` takes only the lexicon, the letters and the list, with no other input. But it treats index 0 as "the first place" and inserts a correction there when its score reaches `first_threshold`, so S4 depends on the **order that S3 produced**, not only on S1's output. That is why the order is fixed (item 2) and why S4 is held to the first-place rule (item 5) separately from `rerank_with`.
- No behaviour changes until step 2, and step 2 is held to byte-identical output for the default strategy.

## Decided by the owner (2026-12-21)

1. **The switches go into the interface, and the command line supports them too.** The first plan was `gateway.toml` for the advanced user; the owner chose the settings page and `pinshuo config` instead (item 7). So all five settings, the strategy and the four switches that today exist only in `gateway.toml`, become settings files in one change, not one moved and four left behind.

## Steps

- Step 0 (done 2026-12-21): this record, and the requirements `F1` to `F10` in `docs/testing/pinyin-input-requirements.md`. Tests for `F1` to `F7` and `F9` came with steps 1 and 2.
- Step 1 (done 2026-12-21): the call in `fuse()` (and in the offline replay `lexicon_replay.rs`) goes through `FusionStrategy` in `gateway/src/frontend/pinyin_merge.rs`; `coverage-majority` is the default and its output is pinned by a recorded test (`F2`). The cross-step first-place test `F1` exists and was checked by two mutations. **Left open:** the two places that enforce the first-place rule (`rerank_with`, `lexicon_correct::apply`) are covered by the same test but still do not share one check.
- Step 2 (done 2026-12-21): `rrf`, `anchor` and `majority` added; the five settings in `pinshuo-config` with validation; the Gateway reads them when a composition starts, `gateway.toml` as the fallback; tests `F3` to `F7` and `F9`; the five rows added to `skills/pinshuo/references/settings.md` (by hand, see `F9`). Two behaviours to know: the settings are kept for the whole composition (reading them on every key was a fault the `F7` test caught), except that `pinyin-lexicon = off` stops learning at once; and a file `on` cannot turn on a lexicon that `lexicon = false` in `gateway.toml` closed. Tests after this step: gateway lib 362, `client_multi_pinyin` 75, `client_pinyin` 58, `pinshuo-config` 137, `pinshuo-cli` 44.
- Step 3 (done 2026-12-21): the settings page group "候选整理" on the pinyin page, in the editing stage after the engine switches (`frontends/ui/src/settings_panel.rs`, no new QML control: a choice row and switch rows). One choice row for the strategy, then the lexicon switch, the injection choice, the context switch and the correction switch in the order of the pipeline; the group note says the order is fixed, the first-place rule cannot be switched off, nothing acts with one backend, and changes apply from the next composition. The full-page snapshot window of the pinyin page grew from 3400 to 4000 px to hold the five rows. `F10` done except a real desktop check. A row with no file shows the default of the table, not what `gateway.toml` would give.
- Step 4 (partly done 2026-12-21): offline scores of the four strategies on the 35000-input corpus of `fusion-eval`, with the production `pinyin_merge.rs` (`pinyin_eval fuse --strategy`, `tools/pinyin-eval/strategy_scores.py`), written to `docs/research/fusion-strategies.md`. Result: `coverage-majority` is best or tied on every set; `rrf` cannot be told apart from it because only one of eleven engines reports how many letters a candidate consumes, so the coverage tiers hardly act; `anchor` loses 1.5 to 4.9 points of top 1; `majority` loses 3.1 to 22.7. **Not done:** the copy in `Pinshuo.Docs` (`experiments/fusion-eval/results`, not writable from the pinshuo session), and the figures in the settings page text (left out until the owner decides how much of an offline number belongs on the page, given the caveats of that note).
- Step 5 (done 2026-12-21): `weighted` and its setting `pinyin-fusion-weights`. A new setting kind `Weights` in `pinshuo-config`: `engine=number` pairs separated by commas, plus signs or whitespace, the number from 0.1 to 10, each engine once, canonical form `wanxiang=2,doubao=0.5`; reading keeps the valid pairs, writing refuses anything else; empty or no file means every engine weighs 1. The Gateway reads the file when a composition starts, **only when the strategy is `weighted`**, and gives each lane the weight of its engine id (1 when not listed). `weighted` is reciprocal rank fusion with `weight / (60 + rank)`; the first place is the best score, with **no first-place anchoring and no majority exception**, because the weights are how the user says which engine to trust and anchoring on the highest-priority engine would take that away. Ties go to the higher-priority engine, then to the rank in it. The other four strategies ignore the weights even when the file exists (`F12`). The settings page has one text row "引擎权重" after the strategy row, and the strategy row quotes the offline scores of step 4 and says they are not online data. **No offline score for `weighted`:** its weights are the user's, and there is no corpus-wide setting to score; `pinyin_eval fuse --strategy weighted` runs with every weight 1.
- Later: the coverage-first measurement (`F11`) is done for the three librime engines and `doubao` (`docs/research/fusion-strategies.md`): `rrf` and `coverage-majority` give the same first candidate, and the default's first page is ahead by 0.04 to 11.6 points. What stays open is online data and consumption from the engines that send none.
