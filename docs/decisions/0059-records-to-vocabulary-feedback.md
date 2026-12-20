# 0059 Records-to-vocabulary feedback: propose hotwords and lexicon entries from the user's own decisions, and let the owner apply them

Status: Proposed (2026-12-19). Nothing here is implemented. It does not change ADR 0036, 0037, 0042, 0044, 0050 or 0057; it adds one offline step that reads what they already record and writes review files.

## Context

The decisions the collector keeps (ADR 0049) say what the user actually typed and said. Three places already use some of it:

- **The personal pinyin lexicon (ADR 0037, 0042)** learns from explicit selections, but only on the merged path of two or more pinyin backends. It learns nothing from a single-backend session, nothing from streaming segments (`from_segments` events, ADR 0054), and nothing from speech.
- **`tools/pinshuo-voice-analysis` (ADR 0057)** already finds short stretches that the engines repeatedly heard differently from the final text, and prints a ready `pinshuo voice-term add` line for each. That covers *misheard words*.
- **The records center (ADR 0050, 0058)** counts all-time Chinese and English vocabulary from the committed text (`/api/stats/vocabulary`), but only to show it. Nothing turns a frequent word into a hotword or a lexicon entry, so the user has to notice and type the command.

On the other side, `scripts/lexicon-candidates.py` in the mono root already proposes words from repository documents, with a review file, a dry run, an `--apply` that goes through the `pinshuo` command, and an `applied.json` that can be undone. That is the shape the user has accepted for feeding vocabulary. It reads documents, not the user's own use.

What is missing is the same loop for **what the user really says and types**.

## Decision (proposed)

1. **Two new candidate sources, one existing.** An offline tool reads the collector's event files (read-only) and writes review files. It never writes vocabularies itself.
   - **Voice hotwords (new).** Words that appear in committed speech text at least `N` times over `D` days, are not yet in `pinshuo voice-hotword list`, are not common words (the same jieba-frequency filter and `scripts/lexicon-stoplist.txt` idea as `lexicon-candidates.py`), and were not undone. Output: one word per line, the format `voice-hotword add` takes.
   - **Pinyin lexicon (new).** `(letters, text)` pairs the user chose at least `N` times where the lexicon could not have learned them: events from a single-backend session, events with `from_segments`, and pinyin decisions whose chosen candidate was not the first. Undone decisions stay out. Sensitive input fields produce no event at all (ADR 0049), so there is nothing to exclude. Output: `word pinyin` lines for `pinshuo lexicon import`, with a count of at most 4, so nothing jumps to first place by itself (ADR 0037's first-place threshold is 5.0).
   - **Voice terms (existing).** Reuse the 0057 analysis. This tool does not compute them a second time; it only lists the 0057 lines in the same review file so there is one place to look.
2. **Home: extend `tools/pinshuo-voice-analysis`, or a sibling `tools/pinshuo-vocab-feedback`.** Open question, see below. Either way it is standard-library Python or Rust with no model, deterministic, and local only. Thresholds are constants at the top of the file, as in 0057.
3. **Review first.** Default output is `candidates.md` plus the apply files (`voice-hotwords.txt`, `pinyin-import.txt`), in a 0700 directory with 0600 files under `~/.local/state/pinshuo/vocab-feedback/<date>/`. Nothing is applied by default.
4. **Applying goes through the `pinshuo` command**, as the skill requires (`voice-hotword add`, `lexicon import --dry-run` then without it). A manifest `applied.json` lists exactly what was added so it can be undone with `voice-hotword remove` or `lexicon remove`. An existing entry with a count not lower than the import count is left alone (the command already does this).
5. **No automatic apply in this decision.** A scheduled run may produce the review files. Applying stays a person's action until the thresholds have been checked against real data (see "Not verified").
6. **The records center stays read-only and counts-only for statistics.** It writes nothing and its statistics routes return no text (ADR 0050, as relaxed by 0058 for the utterances page only). A "Suggestions" page that shows the candidates, with the command to copy, is possible later and would follow 0058's stance that the owner decides who can reach the service; it is not part of this decision.
7. **Privacy.** The review files hold the user's own words. They are not logged, not committed, not uploaded, not pasted into documents or chat, and not sent to any engine other than through the vocabulary the user applies. Logs of the tool record counts only.

## Open questions

- Home of the tool (item 2): extending `voice_analysis.py` keeps one reader of the events, but it is built around audio; a sibling tool is cleaner but duplicates the event reader.
- Whether a Chinese word that is a proper name for the user (a project, a person) should be proposed at a lower count than a general word. The `lexicon-candidates.py` experience is that documents give many general words that hurt ordinary sentences; the same risk applies here, only less, because these words were actually said.
- Whether hotwords should expire. ADR 0037's lexicon decays; the hotword list does not. A hotword that stopped being used still biases recognition.
- Cloud engines (azure and the vendors' own) receive hotwords. Hotwords proposed from the user's speech would be sent to them. The user must be told before the first apply; ADR 0036 and the engine declarations (ADR 0008) are where the exact behaviour per engine lives, and it has not been re-read for this draft.

## Not done

- No code, no API, no page, no schedule.
- No change to what the collector records. The needed fields (committed text, per-engine text, preedit letters, `from_segments`, `undone`, `rechosen`) are read from the events as ADR 0049 and 0054 define them; this draft has not rechecked each field name against `ingest.proto`.
- No use of the retained audio (ADR 0056): this loop needs text only.

## Not verified

- The thresholds `N` and `D` have no value yet. They must be chosen by running the tool on the user's own events and reading the review file, not guessed here. A first run should be a dry run with the review file only.
- That the proposed pinyin entries really would have helped: the lexicon only acts on the merged path of two or more backends (ADR 0042), so entries learned from single-backend sessions have no effect until the user runs more than one backend. The tool should say so in the review file.

## Verification plan

- Unit tests on synthetic event files: a frequent speech word is proposed, a word already in the hotword list is not, an undone decision is not counted, a re-chosen speech decision counts by the new text, a sensitive-field pinyin composition never appears, and the output files are 0600 in a 0700 directory.
- A dry run on the owner's real events, reading the review file together, before any `--apply` exists.
