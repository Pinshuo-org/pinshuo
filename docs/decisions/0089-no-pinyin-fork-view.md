# 0089 No fork view for pinyin candidates

Status: Accepted (2026-12-30).

## Context

Decision 0088 lets the user pick a voice result fork by fork. We asked whether pinyin should get the same view: take each place where the engines differ, pick a reading there, and compose the sentence.

## Decision

We will not build a fork view for pinyin, including a keyboard prototype in panel input or in the candidate window. The voice fork view (decision 0088) is not affected.

## Measurement

400 pure-Chinese fragments of 6 to 14 characters, half from Pinshuo documents and half from NEU documents, typed as toneless pinyin with no context. Each backend was called directly with `gateway/examples/pinyin_eval.rs` and the results fused offline. A sentence counts only if it matches character for character. The four engines are `sogou`, `qqpinyin`, `wanxiang` and `doubao`.

| Sentences out of 400 | Without the personal lexicon | With it |
| --- | --- | --- |
| Original among the first 15 whole-sentence candidates | 276 | 283 |
| Original composable word by word from each engine's first candidate | 271 | 282 |
| Composable but not among the candidates | 4 | 6 |

- With all seven engines (adding `baidu`, `wetype` and `xunfei`), composing rescues 4 sentences without the lexicon and 8 with it.
- Composing character by character, without the lexicon, rescues 8 sentences with four engines and 13 with seven.
- The lexicon column applies the correction rule of decision 0044 in a Python script, with the lexicon as it was on 2026-12-30. It leaves out time decay and the injection of whole-input entries. Some lexicon entries were imported from repository documents, so the column is optimistic for the Pinshuo half.
- The test did not compare key presses with picking words segment by segment (decision 0047).

The scripts and raw data are not in the repository. They are on the Mac that ran the test, in `~/.local/state/pinshuo-fork-eval/2026-12-30/`.

## When to reconsider

Reopen this if a measurement on the same basis shows composing rescuing far more sentences than the candidate list holds, or if picking forks is shown to take clearly fewer key presses than picking segment by segment.
