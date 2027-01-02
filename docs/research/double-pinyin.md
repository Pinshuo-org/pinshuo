# Research: double pinyin as its own input path and provider kind

Research date: 2026-12-19. Status: research note, not a decision. Nothing here is implemented. The decision record that takes it forward is ADR 0063 (Proposed).

**Updated 2026-12-19** after the P0 evaluation and code checks. Each change is marked *Corrected* or *Verified*. Unmarked statements are as first written and were not re-checked. Measurements are in `docs/research/double-pinyin-eval.md`.

**Corrections on the P1 check (2026-12-19).** Checked against the rime-ice schema at the eval's commit `a324536f` and the four `cn_dicts` files, through `tools/double-pinyin-eval/gen_scheme_fixture.py`:

- *Corrected:* section 3 says the algebra is at flypy lines 173-200. In the rime-ice file at `a324536f` the speller algebra starts at line 340, and `preedit_format` is at line 175. The 173-200 range was for the Wanxiang copy, which was not read.
- *Verified:* the delimiter `" '"` is at line 339 (section 4 left this open).
- *Corrected:* section 4 says `syllables.rs` is a 419-syllable splitter. The table in the file has 438 entries. ADR 0046 also says 419. The 419 figure belongs to the flypy schema's dictionary inventory, which is a different list.
- *Missing:* the codes are not all two keys. `m` and `n` are one key, and `hng` is three keys. The scheme crate handles them.
- *Missing:* `ng` and `lo` cannot be typed as themselves: their keys show `neng` and `luo`. The eval's "417 of 419" counts keys against their display, so these two were not counted as failures.

**Provenance.** This note is the final report of a read-only agent session, lightly edited. The session could read files but could not run anything (the shell was refused), so every statement about runtime behaviour is "not verified", and code citations were not all re-checked by a second reader. Treat file and line references as pointers to verify before relying on them. No user data (history, collector events, retained audio, the personal lexicon) was read.

**Method and limits.** Nothing was edited, committed or pushed. The shell tool was refused in this session, so I could not run `git log` or any tests. Findings come from reading files and searching them. I checked the sub-agents' key claims against the files. In the Wanxiang data directory I read only the `double_pinyin*.schema.yaml` files and the directory listing (which showed file names, including userdb file names). I opened no userdb, history, collector, audio or records data. Claims marked "not verified" were not checked at runtime.

**What "separate path and provider" means here.** Pinyin and voice are separate today at the packaging, plugin and stream level, not as a field in a shared session. A third kind needs its own frontend entry, its own engine feature, its own preference and its own keyed state. It should not be a mode flag inside the full-pinyin path.

## 1. Separation today, and what a third kind needs

| Layer | Today | What double pinyin needs |
|---|---|---|
| Packaging | Components `common`, `pinyin`, `voice` (AGENTS.md; `packaging/`) | Decide whether it ships in `pinyin` or a new component. If new, update spec, `debian/control`, PKGBUILD, `.release/assets.expect` |
| fcitx5 | Two addons: `pinshuo` as InputMethod (`src/pinyin.cpp:11`) and `pinshuo-voice` as Module (`src/voice.cpp:10`); IM entry `pinshuo-im.conf` | A new IM entry and addon factory, or one addon started with a path argument |
| IBus | One binary, `--engine pinshuo\|pinshuo-voice` (`src/main.rs:25-44`), two XML components | A new engine name and XML component |
| TSF | Pinyin only in v1 (0015); voice added by 0094. Profile GUID `{93B0ACEC…}`, disabled by default (`dll/src/com.rs:18-20`, `:137`) | A new profile GUID, disabled by default. Never reuse the existing one |
| UI helper | Toolbar has no pinyin or voice switch (`ui/src/toolbar.rs:1`). Settings panel has `PINYIN_INPUT_CHOICES` (`settings_panel.rs:284`) | A toolbar choice written to a file, like `voice-suffix-override`, or a settings choice |
| Client protocol | `Capability` enum PINYIN=1, SPEECH=2 (`client.proto:116-120`). Separate streams `PinyinEvents` and `SessionEvents`. No path or scheme field anywhere | An additive optional field (new field number, no reuse) |
| Gateway | Backends selected by declared capability (`route.rs:211-215`). Ordering from priority param or `pinyin_engines` (`config.rs:78,85`) | Routing keyed by (path, scheme) |
| Settings | `pinyin-input` (classic or panel, local file, 0046), `pinyin-engines` (`settings.rs:257`), `speech-engines` (`:251`). The `SETTINGS` table has **22** entries (`:94-264`), but AGENTS.md says 20 | `double-pinyin-engines` (0025 pattern) and a `pinyin-scheme` setting |
| Tray | Rows built from `ServiceOverview` (`ui/src/tray.rs`, `overview.rs`) | Show the active path and scheme |
| Records | `DecisionEvent` oneof: pinyin, speech, correction, speech_miss (`ingest.proto:83-92`). No path or scheme dimension | Additive `path` and `scheme` enum on `PinyinDecision` |

## 2. Engine protocol options

| Option | Shape | Fit with 0023 | Cost and risk | Verdict |
|---|---|---|---|---|
| (a) Feature `double-pinyin` (rev 1) plus param `scheme`; existing Pinyin rpcs gated by it | No new rpc. Backend declares its scheme | Yes. Capability is a feature key, not a response field (AGENTS.md:24) | Feature registry, `KNOWN` table and `validate` in `declaration.rs:301-420` (the rule at `:396-397` requires pinyin or speech; it must accept double-pinyin). A double backend must not declare `pinyin`, or full-pinyin routing picks it up | **Recommended** |
| (b) New rpcs such as `DoublePinyinKey` | Duplicates the surface | Works but adds rpcs | Stubs in every backend, and per `features.md:111` a minor bump | Reject. The output shape is the same |
| (c) Frontend maps double keys to full letters, sends full pinyin | No engine change | Not a provider | The mapping lives in the frontend. Cannot use librime's double-pinyin schemas or dictionaries. It is the "setting hidden inside full pinyin" the owner rejected | Prototype only |

**Protocol bump.** *Verified 2026-12-19.* The docs conflict. `features.md:24` and `engine.proto:7-8` say minor goes up when features or optional fields are added. `features.md:111` gives a narrower trigger: when a new rpc or message is needed. Practice follows the first reading: each feature so far raised `ENGINE_PROTOCOL_MINOR` by one (`crates/pinshuo-proto/src/lib.rs:9`; resource-usage 0→1 in `087fcb5`, key-batch 1→2 in `96d6436`, self-learning 2→3 in `0997cca`, audio-input 3→4 in `3235690`). `features.md:27` records the same numbers. Recommend minor 5, major unchanged. No `GetCapabilitiesResponse` field is added. *Corrected:* `engine.proto:85` (`uint32 minor = 2; // currently 0`) is stale. The code constant is the source of truth; the `.proto` value is only a comment and has not been updated since minor 0.

## 3. Which backends can serve it

- **Wanxiang (only candidate today).** The data directory has seven double-pinyin schemas: `double_pinyin` (自然码), `_abc` (智能ABC), `_flypy` (小鹤), `_jiajia` (拼音加加), `_mspy` (微软), `_sogou` (搜狗), `_ziguang` (紫光). The same set is under `others/no_lua_schema/`. *Verified 2026-12-19:* the seven names are in the owner's Rime directory listing (names only). The `others/no_lua_schema/` copy was not checked.
  - Mechanism: speller algebra `xform` rules remap double keys to full-pinyin spellings (flypy lines 173-200). `preedit_format` expands them for display (lines 175-178).
  - Caveats (header lines 8-13): the schemas depend on `melt_eng` and `radical_pinyin`, whose algebra needs manual patches. They use `custom_phrase_double.txt`.
- **Switching schemes.** `--schema` is a process argument (`backends/wanxiang/src/main.rs:50-52`, README:95-107). One container per scheme is the documented pattern (README:122-124; compose has rime-ice and rime-frost services). `--engine-id` gives each its identity and `--pinyin-priority` its order.
  - `EngineRestart` restarts with the same arguments (`admin.proto:36`). So it cannot change scheme. Options: run one container per scheme and let the Gateway choose (no restart on switch), or restart with new arguments. Memory per container is not measured.
- **qingjian, libime.** Full pinyin only. Their READMEs say double pinyin is not exposed (`qingjian/README.md:66`, `libime/README.md:74`).
- **Private adapters** (`pinshuo-ime-adapters`): no mention of 双拼 or double pinyin in AGENTS.md or README (grep, read-only).

## 4. Frontend core impact

- **Reusable:** `segment_input.rs` key handling, the panel model in `segments.rs` (`type_letter` :527, `backspace` :606, commit paths), the Ctrl+arrow segment jump, and the requirement IDs for backspace and overlong input (`pinyin-input-requirements.md`).
- **Must be written or changed:**
  - `syllables.rs` is a 419-syllable full-pinyin splitter (`split` :131, `align` :188). Its callers assume full pinyin: `segments.rs` `normalize` (:57-81), `refine_plan` (:1106), `chunks_of` (:1217), `spaced` (:1415).
  - Auto-chunk (0046) and click-to-edit chunks depend on it. The splitter rule is "character count decides, longest first" (0046 line 29, in the Alternatives section; item 3 states it too). *Verified 2026-12-19:* the one-block fallback exists. 0046 item 4 says a segment that cannot be aligned "is one chunk as a whole" (`docs/decisions/0046-panel-input-auto-chunk.md:18`).
  - Double pinyin needs a keystroke-to-syllable parser per scheme. Zero-initial rules: measured for flypy only (`double-pinyin-eval.md` §2). Apostrophe: *Corrected 2026-12-19.* `pinyin.rs:123` is a keysym-to-VK table row (`0x27 => 0xDE`), not a gate. The classic path passes `'` through; the panel path drops it (`frontends/core/src/segments.rs:2137`). The schema delimiter `" '"` (flypy line 339 was not re-checked) still needs a decision.
  - Preedit: *Verified at runtime 2026-12-19.* The backend returns expanded pinyin with apostrophes between syllables, and `consumed` is empty for both schemes. The partial-selection replay built on this fails for double pinyin (0 of 45 remainders correct); see `double-pinyin-eval.md` §6.
  - Backspace: per keystroke works. Chunk boundaries need the new parser.
  - Key batch (0033): *Verified 2026-12-19.* The Gateway replays the remaining letters through `more_keys` for prefix candidates: `call_keys` (`gateway/src/frontend/pinyin_multi.rs:1428`) is called at `:1586`, and `:887-888` is the doc comment that describes it. These are full-pinyin letters, so replay must never cross paths. The same letter-replay problem would appear here for double input. 0033 item 5, which says the Gateway does not use `more_keys`, is stale.
  - Reopen last choice (0030): voice only, no change.
- **Scheme table home:** a new crate, `crates/pinshuo-scheme`, holding the shengmu/yunmu key maps, scheme list and double-key splitter. Not `pinshuo-symbols`, which covers only symbols and punctuation (AGENTS.md:34). Consumers: `frontends/core`, the TSF workspace and UI workspace (path dependencies), Gateway, probe, offline eval.

## 5. Gateway and fusion

- `pinyin_merge.rs` deduplicates by `(text, consumed)` (`:8`, `:132-133`). Safe only within one path and scheme.
- `letters()` (`pinyin_multi.rs:1542-1548`) keeps a–z and knows nothing about syllables. Keystrokes would pass through unchanged. It must be path-aware.
- Lexicon key `(letters, text)` (0037; `lexicon.rs:4-6`) needs a scheme field. The file format is shared with `pinshuo-config` (`lexicon.jsonl`), so the migration must be aligned on both sides.
- Context rerank (0022; `context.rs:9-10`) groups by consumed count and script. The group key needs the path.
- Two double providers:
  - Same scheme: fuse, with the source shown per candidate (0014).
  - Different schemes: must not fuse. Their keystroke alphabets differ. Show only the active scheme's lanes. Report the conflict the way the startup conflict is reported today (`gateway.rs:325-346`).

## 6. User experience and settings

- **Path choice.** A separate IM entry per path (fcitx5 addon, IBus engine, TSF profile) is the only option that avoids mixing inside a composition. Each frontend instance has one path, like the separate plugins in 0004. A toolbar switch can be a secondary option, but it must not change path mid-composition.
- **Scheme.** A `pinyin-scheme` setting, with values from the scheme crate. The default is an owner decision.
- **Engine preference.** A separate list per path (0025). Profiles (0039) write the whole list, so profiles need a per-path variant.
- **Candidate card and tray.** Scheme name in the source tag (0014). Path and running schemes in the tray status.
- **Records.** `path` and `scheme` as enums. No text. Counts only (0050).

## 7. Tests

- **Exists:**
  - Probe profiles (`tools/pinshuo-probe/src/lib.rs:68-79`). Check P3 expects preedit equal to the typed letters (`checks.rs:328-345`), which fails for an expanded preedit. A path-aware profile is needed.
  - Wanxiang: `backends/wanxiang/tests/run-in-container.sh test` (real librime) and `smoke-real-wanxiang.sh <dir>`.
  - Frontend core: `syllables.rs` unit tests (:213-340), chunk tests (`segments.rs:2181-2270`), `tests/segmented_keys.rs` (`auto_chunk` at :519, :570).
- **Docs first.** Add a double-pinyin section to `docs/testing/pinyin-input-requirements.md` before any test (AGENTS.md:21).
- **Offline evaluation (done 2026-12-19; see `double-pinyin-eval.md`).** Take synthetic sentences (`tools/vocab-corpus/`, `gateway/testdata/vocab-eval.tsv`; contents not opened). Convert each full-pinyin syllable to its double-key sequence with the scheme table. Run Wanxiang with `--schema double_pinyin_flypy` in a container, using a fresh temp user directory and copies of only the schema and dictionary files. Measure top-1 and top-5 against full pinyin on the same sentences. Also check the round trip (keys to preedit to full pinyin equals the input) and the `consumed` counts. Never point it at the real user data directory.

## 8. Phased plan and decision records

Records the session proposed (it assumed 0060 to 0066 were free). ADR 0063 is the umbrella for the first of them; the rest are listed there as pending, to be numbered when written:

| No. | Subject |
|---|---|
| first | Double pinyin as its own input path (scope, separate IM entries, no mixing within a session) |
| 2 | Engine feature `double-pinyin` with param `scheme`; `validate` change; minor 5 |
| 3 | Client contract: additive path and scheme field |
| 4 | Scheme table crate `pinshuo-scheme` |
| 5 | Gateway routing, fusion, lexicon, rerank and replay keyed by (path, scheme) |
| 6 | Records dimension |
| 7 | Settings and UI: `pinyin-scheme`, `double-pinyin-engines`, IM entries |

- **P0 (smallest first step, no contract change; done 2026-12-19):** offline evaluation with Wanxiang flypy in a container, plus the requirements section. Output: measured accuracy, preedit format and `consumed` semantics, and a draft of the first record (ADR 0063).
- **P1:** `pinshuo-scheme` crate and the frontend-core chunker behind a path flag, with tests.
- **P2:** engine feature, Wanxiang declaration, probe profile, Gateway path routing.
- **P3:** client path field; fcitx5, IBus and TSF IM entries; settings; UI.
- **P4:** records dimension, lexicon migration, packaging.

## Open questions and risks

1. Which schemes to ship first. Seven are in the data; flypy is the obvious first candidate, but this is the owner's call.
2. *Settled 2026-12-19 (P0):* the preedit is expanded and `consumed` is empty. The partial-selection replay blocker and the keystroke-count contract are open; see ADR 0063.
3. Zero-initial rules: measured for flypy only. Apostrophe: no effect on the corpus, and the panel path drops it.
4. Several schemes at once means several containers. Memory is not measured.
5. Separate IM entries mean more install entries and packaging changes. A single entry with a path toggle is cheaper but mixes state. Owner choice.
6. Wanxiang schemas need `custom_phrase_double.txt` and manual algebra patches for `melt_eng` and `radical_pinyin` (schema header lines 8-13).
7. Doc drift to fix alongside: 0033 item 5 (stale, see §4); AGENTS.md "20 settings" against 22 in code; the `features.md` minor rule against practice; `engine.proto:85` "currently 0" (*verified stale 2026-12-19*).
8. The personal lexicon and context rerank will mix full and double entries unless keyed by path (§5). A migration is needed for existing lexicon files.
