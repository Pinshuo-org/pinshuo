# 0092 A voiceprint vote at the forks, and engines weighted by how often they are picked

Status: Proposed (2026-12-31).

## Context

The fork view (decision 0088) recommends, at every fork, the reading most engines give. Two kinds of knowledge were not used: how each engine has done with this person, and how the person sounds when they mean a given word. Decision 0091 started recording the second.

Measured offline on the author's retained audio and confirmed cards, the newer forks scored with only what came before them:

- Counting engines picked the confirmed reading 81.5% of the time. Weighting each engine by the square of its share of picked places, `p = (won + 5) / (places + 10)`, gave 88.3%. The weights of the evaluation corpus, `0.5 + p` (decision 0032), gave 81.4%.
- The sound as one more engine, voting only when the closest memory leads the next by 0.05 or more, raised plain counting from 81.4% to 82.5%. As the only judge it was worse than the engines' history.
- Together they do not add up. With engines weighted by `p²` (88.26% in that run), adding the vote with weight 0.25 gave 88.39%, with 0.5 gave 88.21%, and with 1 gave 83.75%. Its vote is right 70% of the time at that threshold.

## Decision

1. A separate local service (`backends/voiceprint`) keeps, for each reading the person confirmed, SenseVoiceSmall encoder vectors of the stretch where they said it. At each fork it compares the new stretch with the memory of each reading and votes for the closest, if at least two readings have a memory and the lead is 0.05 or more. It can only vote for a reading some engine gave.
2. The Gateway hands the service the audio at release, shows the choice card without waiting, then asks. The answer comes back as `SpeechChoice.voice_votes` on the same card. An answer later than 500 ms after the card appeared is not shown. The default text and the countdown do not change.
3. In the fork view the vote is one more dot, named 声纹, on its reading, and it counts on the recommended route as much as an engine with no record (0.25). The recommended route weighs engines by `p²` from the record the card already carries.
4. A person's confirmation teaches the service; a countdown or an automatic pick does not. A field whose input is not to be learnt from sends no audio.
5. `SpeechDecision` records `voiceprint_ms`, `voiceprint_timeout` (too late to show, or no answer) and `voiceprint_forks`: for every reading of every fork the service could cut, its similarity and how many cuts it remembered, positions and numbers only. With `lanes` and `forks` of the same event, another margin or weight can be replayed without the audio. A late answer is waited for up to 10 s so it can be recorded; one that arrives after the decision is lost. The Gateway logs the counts and the time.
6. Off unless `[gateway] speech_voiceprint_socket` is set.

## Consequences

- Measured so far, the vote hardly changes which reading is recommended; the gain on the recommended route comes from the weighting. It is shown as an opinion of its own and stays off by default. Whether it earns its cost (a model in memory, a file of voice vectors) is to be judged again with a larger memory and real use.
- The service keeps confirmed words with vectors of the person's voice (`memory.jsonl`, 0600), separate from the retained audio. `pinshuo voice-audio clear` does not remove it; deleting the file does.
- It needs the audio in the Gateway, so engines that read the microphone themselves give no vote.
- Latency measured on `linux01` with synthetic audio and 8 threads: encoding took 127 ms for 2.5 s of speech and 2.3 s for 60 s. Long utterances will miss the 500 ms; `voiceprint_timeout` shows how often.
- A reopened card has no vote.
- The figures above come from one speaker, the threshold was read off the test data, and they have no confidence intervals.
