# 0095 Forks chained in advance, and measuring what people do with the offer

Status: Accepted (2027-01-02).

## Context

The fork view (decision 0088) showed its end button only after every column had been visited, including columns where nearly everything pointed at the default reading. Nothing recorded how often the offered reading was the one confirmed, so a better rule could not be judged.

## Decision

1. A column is chained in advance when, at each of its forks, the reading committed by default is at least 0.95 likely to be the one confirmed, by the model of item 5. Without a model, the reading has to hold at least 0.8 of the weight behind the fork (engines weighted as in decision 0092, and the voiceprint vote). Only the default reading is ever chained, so what Enter and the countdown commit does not change. Nothing is chained once another row is highlighted or a composed sentence comes back.
2. The end button and the switches after it (decision 0090) are there from the start. A column does not have to be visited before "上屏". This replaces item 4 of decision 0088 on that point.
3. One card in ten, chosen by a hash of its readings, is a trial: nothing is chained in advance and the readings stand in reverse order.
The setting `voice-fork-prechain` (default `on`) turns items 1 and 3 off together; item 2 stays.

4. Each `ForkMark` carries `flags`: 1 measured, 2 not the suggested reading, 4 the chaining rule holds, 8 not the reading first offered, 16 trial card, 32 the rule was the model's. `GET /api/stats/speech` counts them under `offers`, usual cards apart from trial ones, with the time taken and the undos.
5. The model is a softmax over a fork's readings and "none of them", on the share of weight, the fraction and identity of the engines, and whether the reading is the default, empty or from one engine. The Gateway fits it on its whole evaluation corpus (decision 0032), in a background thread started by the first card of the process, and sends the weights with the card (`SpeechChoice.fork_model`). The UI applies it to its own forks. With no corpus, or fewer than 500 forks in it, there is no model.
6. A rule or model goes into the card only after it is clearly better in replay: `pinshuo-gateway --eval-corpus` fits on the oldest 70% of the cards and measures the model and several simple rules on the rest.

Replay of 2027-01-02, 5664 forks on the newest 1307 cards:

| rule | forks filled | right |
| --- | --- | --- |
| default reading holds at least 0.8 of the weight | 35.5% | 93.4% |
| model, at least 0.95 | 48.0% | 94.4% |

Every reading the model put at 0.95 or more was the default, so chaining only the default costs it nothing.

## Consequences

- The marks reach the event only when the card was confirmed from the fork view (a click, a sweep, the button, or Enter after a pick). A card left to Enter or the countdown untouched is not measured, so the counts describe the cards people worked on.
- A trial card changes the order and the chaining together, so the difference between `usual` and `trial` is the effect of both.
- Chaining a column invites a person to leave it alone. Confirmed text from such cards leans toward the default, which matters when it is used to judge engines or fit a model.
- The model is fitted and replayed on forks cut by the Gateway's alignment, with no voiceprint vote, and applied to forks cut by the helper. The 94.4% is not a measurement of the card; the `offers` counts are.
- A card that arrives before the fit has finished uses the 0.8 rule.
