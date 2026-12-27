# Web demo

Try Pinshuo in a browser, without installing it. Two static pages:

| Page | What runs there |
| --- | --- |
| `/` | A recreation of typing and dictation: candidate window, voice results, toolbar, card themes |
| `/records/` | The records center, built from the unchanged sources in `records/web`, over made-up data |

The product is native (fcitx5, IBus, TSF, InputMethodKit, a Qt helper), so the first page is written for the demo. Keep it in step with the product when keys, the card or the voice choice change.

## What is real and what is made up

- **Pinyin** is decoded in the page from `public/pinyin.txt`, with no grammar model. The installed app does much better.
- **The other two pinyin engines** exist only for `nihao`, `shurufa` and `yuyin` (`src/ime/multi.ts`).
- **Voice** records nothing. Each sample sentence carries what the engines "heard" and its translation (`src/ime/voice.ts`).
- **Records** are answered by `src/records/mock.ts`. It is typed with the records center's own API types, so an API change fails the type check.
- **Themes** are the product's own files, `crates/pinshuo-config/themes/*.json`.

## Run it

```bash
pnpm --dir ../records/web install   # the records page is compiled from there
pnpm install
pnpm dev
pnpm test
pnpm build                          # into dist/, with relative addresses
```

## Guided tours

A tour starts from `?tour=<id>` or from "Guided tours" in the demo bar. `@hagicode/ui/demo-bar` and `demo-tour` run the bar and the tours, as in the HagiCode, SuperDucky and ModSift demos. The flows and their texts (Chinese and English) are in `src/tours.ts`: `type-pinyin`, `voice-choice`, `voice-majority`, `voice-translate`, `card-themes`, `records-overview`.

A step finds its element by `data-tour`; `tests/tours.test.tsx` walks every tour and fails when a target is gone. A published link keeps naming the same tour, so do not rename an id.

## Publishing

Not published yet. This repository's GitHub Pages site is the APT repository, and `release.yml` replaces the whole site on each release, so the demo needs a site of its own. `deploy/demo-site-pages.yml` is the workflow for a separate repository that only publishes it.

The demo loads no analytics.

## Dictionary

`public/pinyin.txt` is a subset of [rime_wanxiang](https://github.com/amzxyz/rime_wanxiang) v18.3.0 by amzxyz and others, licensed [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). Changes: only common words and characters are kept, tone marks are removed and frequencies are rounded. Rebuild it with:

```bash
python3 -I scripts/build-dict.py rime-wanxiang-base.zip public/pinyin.txt
```
