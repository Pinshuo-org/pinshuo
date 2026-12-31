# 0088 Picking readings fork by fork on the voice choice card

Status: Proposed (2026-12-30).

## Context

The choice card lists one row per distinct result (decision 0007), so only one engine's whole sentence can be chosen. When the engines are each right about different words, no row is the sentence the user said.

## Decision

1. When the results are aligned, the places where they differ are gathered at the top, one column of readings each, and the whole sentence runs underneath as ordinary text; pointing at a column lights its places in the sentence. It is the default; "看逐行" goes back to one row per result. The forks are built on the committed result unless another one has more results in common with it, in which case the first of those is the base; moving the highlight with the arrows to a result outside the base's group rebuilds them on it. A result with too little in common with the base takes no part (highlighting it shows its own text, until a reading is picked); a column shows five readings at most. The columns stand on one track that never wraps, seen through a window as wide as the card: moving the pointer right in the right half draws later columns toward the middle (and left in the left half goes back), the wheel or trackpad moves it, a sweep held near a side scrolls it, a mark on each side counts the columns out of view and pages to them, and a word in the sentence brings its column to the middle. While recognizing it follows the newest column; the choice card starts at the first. Looking further along stops the countdown, so a card cannot commit while forks are still being read. Only when fewer than two results can be aligned, or the card is too tall for the screen, does it keep the rows.
2. The readings that would be committed by default (the item the countdown selects) share one row, the others alternate above and below. Pressing a reading and sweeping across picks one at each fork. A difference that repeats is one column, picked once for all its places.
3. A majority no longer folds the card into one line (decision 0027) when the fork view is shown.
4. Releasing the mouse does not commit, except on the end button: once every column is chained, a "上屏" button follows the last one, and clicking it or letting a sweep go on it commits. The helper sends `ChoiceComposed`, the frontend stops the countdown and remembers the sentence, and Enter or "上屏" commits it. Moving the highlight with the arrow keys drops the sentence and shows that item's readings. Number keys still commit an item as it is.
   The footer also has a "推荐路线" button, which commits in one click the sentence that takes, at every fork, the reading most engines give (a tie goes to the reading committed by default, else the first listed). Results that take no part in the forks are not counted.
5. `ChoicePicked` and `SpeechChooseRequest` carry the sentence (`text`). The Gateway commits it through the same path as an item; a sentence equal to an item counts as that item. A mixed one belongs to no engine as a whole: it is exported with no engine and does not change the remembered selection.
7. The pick rate is scored per place, not per card. On a card a person answered (a composed sentence or a whole item), the committed sentence is compared with every item: each place where they differ is one chance for every engine on the card, won where its text reads like the committed one. An English word is one place, a difference that repeats counts once, and a result with too little in common with the committed one marks out no places and wins none. The choice record changes format (`v` 2); older lines are not read. The records center still judges by the chosen item and leaves composed sentences out.

6. While recognition is still going on the lanes are spliced into the same view as their text arrives. The base is the text most lanes have something in common with, the longest of those; before any text there is a start screen, and the view never falls back to the lanes by itself; a lane still speaking takes no part after the last thing it shares with it, so lagging behind makes no fork; the middle row is the most common reading. It only shows: picking happens on the choice card, and early picking of a lane (decision 0028) is under "看逐行".

## Consequences

- Frontend, helper and Gateway have to be updated together. An older Gateway ignores `text` and commits the highlighted item.
- Forks are as small as the character alignment makes them, often a single Chinese character.
- Arrow keys still walk whole items; there is no per-fork keyboard selection.
