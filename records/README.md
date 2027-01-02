# pinshuo-records

Pinshuo records center (decision 0050): reads the `events-*.jsonl` written by the collector (`tools/pinshuo-collector`), counts input and output per day, and serves them to the statistics page through a read-only HTTP API.

## Running

```sh
# page
cd records/web && pnpm install && pnpm build

# service (the data directory is the collector's data directory, read-only)
cargo run -p pinshuo-records -- --data-dir ~/.local/share/pinshuo/collector --web-dir records/web/dist
# open http://127.0.0.1:8787 in a browser
```

Page development: start the service as above first, then run `cd records/web && pnpm dev`; `/api` is proxied to `127.0.0.1:8787`.

Container: `podman build -f records/Containerfile -t pinshuo-records:local .`, or `podman compose -f deploy/compose.yaml --profile records up -d records`
(mounts the same data directory as the collector, read-only; the port is published only to the host loopback; set `PINSHUO_RECORDS_PORT` to change the port).

## Local install and PWA

```sh
bash deploy/pinshuo.sh build records      # build the image
bash deploy/pinshuo.sh restart-records    # start (or restart) the records center only; normally it starts with `up`
# open http://127.0.0.1:8787 in a browser
```

Once the local Traefik proxy serves it as `https://pinshuo.n.hagicode.com`, Chrome's address bar shows "Install". The route file is `deploy/traefik/pinshuo-records.yaml`; the install steps and caveats (no authentication on the LAN; the certificate is a public Let's Encrypt one, so no root certificate has to be installed) are at the top of that file.
The page's PWA: `web/public/manifest.webmanifest`, `sw.js`, and the icons (`icon.svg` is the source; the PNGs are rendered from it). `/api/` is not cached, so offline the shell opens but shows no data.

## API

Parameters: `days` (1 to 366, default 30) and `tz_offset_minutes` (the local time's offset from UTC in minutes; 480 for UTC+8; -840 to 840; default 0). Responses contain only counts, except the utterance routes below.

| Path | Content |
| --- | --- |
| `GET /api/health` | `{"ok":true}` |
| `GET /api/status` | file count, decision count, earliest and latest event times, gap and restart counts, unreadable line count |
| `GET /api/stats/daily` | the last `days` days, one item per day, days without decisions zero-filled |
| `GET /api/stats/summary` | totals for the same window, plus the distribution by pinyin source backend and speech engine |
| `GET /api/stats/quality` | pinyin quality over the window (decision 0053): rank distribution, first-choice rate, mean reciprocal rank, undo rate, split by personal lexicon, source backend, fused backends, word length and input path (candidate list or panel segments, decision 0054); `undo_follow_up` splits undone candidate-list selections by whether the undone word was the first candidate and by the next selection within 30 s in the same Gateway run (same number of letters at the first or a lower candidate, different letters, speech, or nothing), counts only |
| `GET /api/stats/speech` | speech engine comparison over the window (decision 0053): agreement, disagreements, how often a person overrode the majority, how often a voice text was undone by Backspace right after it went in (`undone`, and per engine `chosen` and `undone`; decision 0064 step 9), and per engine its pick rate, agreement with the majority, failures, timeouts, silences and answer time (median and 90th percentile, overall and split by how long the key was held: `answered_by_hold`, buckets in seconds `<5`, `5-10`, `10-20`, `20-40`, `40+`); also how long the key was held and how long people waited (decision 0054); under `offers`, what people did with the fork view, usual cards apart from trial ones (decision 0095) |
| `GET /api/stats/hourly` | decisions and output characters for each local hour of the day, summed over the window (decision 0053) |
| `GET /api/utterances`, `GET /api/utterances/{id}/audio` | **Text and sound, unlike the rows above** (decision 0058): the retained utterances (text, what each engine heard, how it was chosen) and their audio. Only with `--audio-dir`; `limit` 1 to 200 |
| `GET /api/stats/vocabulary` | all-time Chinese and English vocabulary frequency counts (no time limit); supports `q`, `lang` (`all`/`zh`/`en`), `limit` (default 100) and `offset` paging |

## Utterances page (decision 0058)

With `--audio-dir <store>` (read-only; `deploy/pinshuo.sh` mounts `<history>/audio` at `/var/lib/pinshuo-audio` and passes it when that directory exists) the menu has "Utterances": each retained utterance with its text, what each engine heard, how it was chosen, and a player. It is served on every address the records center is reachable at, like the rest of the page; who can reach it is up to how you host it (see "No authentication"). Retention itself is set in `gateway.toml` (`speech_audio_retain_dir`, decision 0056).

## Definitions

- Input: for pinyin, the letters consumed by selection (`input_letters`); for speech, the number of speech segments (`speech_segments`; the events have no speech duration).
- Output: characters committed (`output_chars`). Pinyin decisions undone by Backspace are not counted and are recorded separately in `pinyin.undone`; speech re-choices count the new text. Voice texts undone by Backspace are treated the same way (decision 0064 step 9): not output, not in `speech.decisions`, counted in `speech.undone`.
- Voice undo rate: `undone / (decisions + undone)` over the window, and per engine `undone / (chosen + undone)`, where an undone text is charged to the engines that gave the chosen text. It is a floor: the frontend only sees whether the first key after the text went in was Backspace (ADR 0037), and an application that reports caret moves hides some undos (ADR 0062 decision B). An undone utterance appears in no other speech figure (agreement, picks, timing).
- De-duplicated by `(boot_id, seq)`. Gaps caused by a Gateway restart or by buffer overwrites are flagged on the page; statistics for those periods are low.
- Vocabulary counts: independent of time; cover every undeleted `events-*.jsonl` in the data directory. Pinyin words are kept as written (single Chinese characters skipped); speech is segmented into Chinese words with `jieba-rs` (single characters skipped); English is split at non-alphanumeric boundaries and lowercased. Decisions undone by Backspace are not counted; speech re-choices count the new text.

## Page menu and shadcn/ui

The page has a sidebar menu with two levels: group → page (Overview, Input and output statistics, Engine performance, Vocabulary stats, Data status). The overview is a set of five panels, one per question: today's output with the window's daily trend (arrow keys read single days), pinyin quality, speech engines, hour-of-day rhythm and data status. Each panel loads its own report (`useReport`), so one failing endpoint leaves the others standing, and each links to the page that answers it in full. A click on a panel opens that page and, where the browser has View Transitions, the panel morphs into it (`navigate` in `web/src/useHashRoute.ts`; reduced motion and other browsers just switch the page). The overview has no footer: the data-status panel carries the gap and unreadable-line warnings.

The menu tree is defined in one place only, `web/src/nav.ts`; routes use the hash (`#/stats/daily`) and do not depend on server fallback. To add a page, add an entry in `nav.ts`, then add a branch in `PageView` in `App.tsx`. Pages that do not use the statistics window (vocabulary, data status) set `usesRange` to `false`, so the top bar does not show "last N days".

The menu uses shadcn/ui (new-york style, Tailwind v4; configured in `web/components.json`). Added: `sidebar`, `collapsible`, `breadcrumb`, `separator`, and the components they pull in: `sheet`, `tooltip`, `button`, `input`, `skeleton`. The component source is in `web/src/components/ui/`; it is this repo's own code and can be edited directly. To add a component: `cd records/web && pnpm dlx shadcn@latest add <component>`.

`src/ui.css` imports only Tailwind's theme and utility classes, not the global preflight (it would change the table, button and heading styles in `styles.css`). The resets for list markers, link underlines and button appearance apply only inside the subtree rendered by shadcn (`@layer base` in `ui.css`). shadcn's palette maps to the variables in `styles.css`; light and dark follow the system. When a new component looks wrong, first check whether its `data-slot` is inside that reset's scope.

## No authentication

It listens on `127.0.0.1` by default. To let other machines view it, publish the port or put a reverse proxy in front; add authentication there if you want it. The utterances page shows text and plays audio, so that choice covers it too.

## Tests

`cargo test -p pinshuo-records`; page: `cd records/web && pnpm test && pnpm build`.
- Quality, speech comparison and hourly reports (decision 0053) use the same window and `tz_offset_minutes`. Pinyin rank buckets are 1st, 2nd to 3rd, 4th to 5th, 6th to 10th and beyond; the undo rate is `undone / (decisions + undone)`. Segments reported by the panel (decision 0054) are counted only in the by-input table, with the share kept at the first candidate; they have no source or lexicon information and are in no other rate or table. Percentiles use the nearest rank and ignore events that did not record a duration.
  Only decisions a person made by hand (`human_confirm`, or re-chosen later) count towards an engine's pick rate: an automatic choice says nothing about which engine was right. An engine is recommended as the default only with at least 20 such decisions.
  The `speech_miss` events add each engine's failures and silences; an engine is blamed for "heard nothing" only when other engines did hear. Responses carry counts only; engine texts are compared in memory and never returned.
