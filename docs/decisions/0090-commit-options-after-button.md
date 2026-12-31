# 0090 Per-sentence switches after the commit button of the fork view

Status: Proposed (2026-12-30).

## Context

The suffix and translation are persistent settings. The user wants to change them for one sentence while committing it, without leaving the sweep across the fork view (decision 0088), and without adding a step to the ordinary case.

## Decision

1. The "上屏" button that ends the chain may be followed by one column per switch: suffix (加尾巴 / 不加尾巴) and translation (翻译 / 不翻译). The default of each stands on the button's row and is what the settings already say (`voice-suffix-enabled` with the toolbar override; the direction of the utterance).
2. Letting go on, or clicking, the first button commits with every default. A sweep that goes on to the right sets the switches it crosses. Once all are set, a second "上屏" follows the last one and commits with them.
3. Sweeping back to the left forgets the switches behind the pointer. The footer button and Enter commit what is set at that moment.
4. A switch is offered only when its setting shows it (`voice-commit-option-suffix`, `voice-commit-option-translate`, both on by default) and it can happen: suffix text is set and the program is not blacklisted; the Gateway can translate.
5. The choice lasts for that sentence and writes no setting. Translation travels as `SpeechChooseRequest.translate`; the suffix stays in the frontend. Switching translation on while it is off uses the first of `voice-translate-directions`.

## Consequences

- Frontend, helper and Gateway have to be updated together. An older Gateway reports `can_translate` false, so the translation switch is not offered.
- The switches exist only in the fork view: not in the row list, not on a number key, not when the countdown commits, not in continuous dictation.
- They appear only once the button does, that is after every fork is chained.
