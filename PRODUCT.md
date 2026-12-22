# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

## Users

- **Primary users**: personal, self-hosted users of the Pinshuo (拼说) input method, who view their daily input statistics on this machine or on LAN devices (a desktop browser or an installed PWA).
- **Core scenario**: at a glance, check today's pinyin and voice input volume, output character count, pinyin first-candidate hit rate and how each engine performed; when needed, check multi-day trends and per-day details.

## Product Purpose

Turn the per-day decision events (`events-YYYY-MM-DD.jsonl`) that `tools/pinshuo-collector` writes to disk into a clear statistics panel that can be opened at any time, answering "how much was input each day, how much was output, and how did pinyin and voice each perform". Success means the user can see the day's input status and long-term changes within seconds, and clearly sees the reason when the data is incomplete.

## Positioning

- **A read-only, on-demand personal input-method records centre**: it reads the local collected event directory and computes results on request (de-duplicating by `(boot_id, seq)` and merging undo/re-selection corrections). It does not build a separate external database and does not write back into collection or Gateway state.
- **A statistics view for the user alone**: the current API provides only counts; within the product boundary, it may later be extended to show the user's own frequent input words and common phrases (for the user's own viewing only).

## Operating Context

- **How it runs**: a Rust (axum) service hosts the static assets of `records/web` and provides a read-only HTTP API (`/api/health`, `/api/status`, `/api/stats/daily`, `/api/stats/summary`, `/api/stats/quality`, `/api/stats/speech`, `/api/stats/hourly`, `/api/stats/vocabulary`), refreshing automatically every 30 seconds. Behind a local reverse proxy (such as `https://pinshuo.n.hagicode.com`), it can be installed as a standalone PWA.
- **Time and day boundary**: collected files are split by UTC date; the frontend sends the browser's timezone offset (`tz_offset_minutes`), so that "today" and per-day statistics match the user's timezone.
- **Offline and cache policy**: `/api/*` always goes to the network and is never cached (to avoid stale numbers misleading the user); the page shell and hashed static assets support a PWA offline shell hint.

## Capabilities and Constraints

- **Statistics scope and definitions**: quick switching between `7 / 30 / 90` days (the API window limit is 366 days); distinguishes pinyin input letter count (`input_letters`), voice segment count (`speech_segments`) and output character count committed to the application (`output_chars`); reports the pinyin first-candidate hit rate, undo count, manual confirmation time, the distribution of pinyin candidate source backends, and the distribution of voice engines and selection methods; pinyin quality (rank distribution, mean reciprocal rank, undo rate by lexicon, backend and word length), a speech engine comparison (agreement, hand-picked share, failures; a default engine is suggested only from enough hand-decided cards) and the hour-of-day rhythm.
- **Honest and transparent constraints**: when the Gateway restarts (`boot_changed`), when gaps caused by buffer overflow appear (`gaps`, `missed_events`), and when lines that cannot be parsed are skipped (`skipped_lines`), the interface must state this truthfully and must not dress up numbers that are lower than they should be.
- **Technical and security boundaries**: the design has no authentication; by default it listens only on loopback or on a controlled LAN proxy. No heavy external database or redundant backend dependencies are introduced. The interface is available in English and Simplified Chinese (the browser's language decides the first visit, then the user's choice is remembered).

## Brand Commitments

- **Product name**: Pinshuo Records Centre (拼说记录中心; Pinshuo Records), part of the Pinshuo (拼说) ecosystem (*One session for pinyin and voice. Swap the engines behind it.*).
- **Existing assets**: `records/web/public/icon.svg`, `records/web/public/icon-maskable.svg`, `records/web/public/manifest.webmanifest` and `records/web/public/sw.js` form the basis of the PWA shell and icon assets.

## Evidence on Hand

- `repos/pinshuo/docs/decisions/0050-records-center.md`: records centre architecture, definitions, PWA policy and verification method.
- `repos/pinshuo/records/README.md`: running, deployment, API routes and definitions.
- `repos/pinshuo/records/web/src/App.tsx`, `repos/pinshuo/records/web/src/BarChart.tsx`, `repos/pinshuo/records/web/src/api.ts`: the existing dashboard, bar chart and API client implementation.
- There are no real production event sample screenshots yet; development and testing use unit tests and synthetic multi-day data for verification.

## Product Principles

1. **The user's own perspective, with controlled transparency**: statistics serve the user reviewing their own input habits; the numbers' definitions are clear, and gaps and anomalies are never hidden.
2. **Lightweight and direct**: open it and see today's focus and recent trends, with no complex configuration or extra storage infrastructure.
3. **Usable across environments**: desktop and mobile browsers, light and dark modes, and online and offline PWA shells all stay clear and readable.

## Accessibility & Inclusion

- Fully supports light (Light) and dark (Dark) themes: the user picks System, Light or Dark (System follows the operating system), and the choice is remembered.
- Meets keyboard accessibility (visible focus states, semantic landmarks and table structure) and WCAG text and control contrast requirements, and respects `prefers-reduced-motion`.
