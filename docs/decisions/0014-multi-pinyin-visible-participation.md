# 0014 Frontend Presentation of Multiple Pinyin Backends: Who Gave the Candidate, Who Is Participating, and Why the Preferred Item Is Preferred

Status: Accepted (2026-12-08). Supplements ADR 0009 (multiple pinyin backends), and corresponds to the multi-engine voice interface of ADR 0007 (engine colors, engine bar).

## Context

ADR 0009 has the Gateway ask several pinyin backends at once and fuse their candidates, but the `CandidatePage` the frontend receives carries only text. The parallel lanes are invisible on the interface: which engine gave which candidate, who dropped out partway, and why the first item is first are not visible to either the user or the tests. The information that parallelism brings (several engines agreeing = more trustworthy; one engine dropping = fewer candidates) goes unused.

The candidate card is a UI that is redrawn on every keystroke, so the presentation can only be persistent, quiet, and aligned; motion is reserved for the moment that "participation changes."

## Decision

1. **Contract: `CandidatePage` gains three optional fields (all new field numbers; empty with a single backend).**
   - `sources` (8, `repeated CandidateSources`): the same length as `texts`; each entry is the IDs of the engines that gave that candidate, ordered by engine priority. A length that does not match `texts` is treated as absent.
   - `lanes` (9, `repeated PinyinLane`): one entry per configured pinyin backend, in configuration order. The state is `ACTIVE` (participating in this composition segment) or `DROPPED` (left: too slow, inconsistent results, disconnected, or unavailable). **Dropped backends are included**, so the interface can show who left.
   - `preferred` (10, `PreferredReason`): the reason for the first item (the preferred item). `ANCHOR` means it is the anchor engine's own first item; `CONSENSUS` means that more than half of the engines strictly ranked another candidate first, replacing the anchor engine's first item (the exception in item 4 of ADR 0009). When only one lane remains it is `UNSPECIFIED`: there is no "preferred" to speak of.
   The interface protocol `protocol/ui` reuses `CandidatePage`, so it does not need to change. The fields carry only engine IDs, with no content beyond pinyin and candidates.
2. **Gateway: `Composition.note`.** Each fusion (`pinyin_multi::rebuild`) also computes the sources, the lane states, and the reason for the preferred item, and `candidate_page()` carries them. Paging, results after a selection, and re-fusion all carry the same data. For the single-backend path, `note` is always `None`, and the page sent out is byte-for-byte identical to before.
3. **Interface (helper process): draw the multi-backend form only when `lanes` has at least two entries.** When the number of sources does not match the number of candidates, no dots are drawn; it is better to omit than to mislabel.
   - **Dot matrix**: to the right of each candidate row, each configured engine has a fixed column. Filled = this engine gave this candidate; hollow = it is participating but did not give it; a dash = it has dropped out. The order matches the engine bar at the bottom, so the same engine sits in the same column on every row and can be read vertically at a glance. A candidate that all participating engines gave gets a faint accent-color backing behind its dots (consensus). Colors follow the voice multi-engine palette, with Sogou, Wanxiang, and Xunfei pinyin added; on light cards the bright colors are darkened to keep contrast.
   - **Preferred label**: only on the first item of the first page, reading "Preferred · main engine" (neutral) or "Preferred · majority agreement" (accent color).
   - **Engine bar**: at the bottom of the card, one chip per lane. When a row is highlighted, the chips of the engines that gave it light up and the others dim; a dropped engine is marked "dropped." This is the only place linked to key presses: as the highlight moves up and down, you can see each candidate's supporters.
   - **One motion**: when an engine drops out partway, its chip shakes once; when it rejoins, it pops once. It plays only within the same continuous input segment, when an earlier roster exists to compare against, and not on every keystroke. Nothing plays when "reduce motion" is set.
   - Screen readers: the card's `Accessible.description` includes "multiple lanes: A and B participating; C dropped."
4. **Not done**: candidate text is not recolored, reordered, or given shortcuts; the raw ranking of an individual engine is not displayed (the protocol does not carry it, and ADR 0009 did not save it); the interface does not let the user choose "which engine to trust" (weight configuration is in the consequences of ADR 0009).

## Consequences

- Costs: `CandidatePage` grows by a few dozen bytes per page; a fixed-width block appears to the right of each candidate row (about 14 pixels per lane, plus space for the "space" label), and the card is wider with multiple backends; a row for the engine bar is added at the bottom, making the card one row taller than with a single backend (with a single backend and a single page, that row did not exist before).
- The engine bar row takes part in the card width calculation and does not exceed `cardMaxW` (560) with three engines. If engine names are very long or there are many (more than six lanes), the interface takes only the first six.
- Verification: four new tests in `gateway/tests/client_multi_pinyin.rs` (sources, majority agreement, dropped markers, single backend not carrying them); `card-pinyin-sources` in `frontends/common/tests/voice-core-harness.cpp` (passed through unchanged into the Scene via the C++ frontend); the session test screenshots of `frontends/ui` and the unit tests of `view.rs`. **Not seen with real multiple pinyin engines or on a real desktop**: the screenshots come from Qt offscreen software rendering, and the motion (shake, pop) was verified only for its trigger conditions, not checked frame by frame.
