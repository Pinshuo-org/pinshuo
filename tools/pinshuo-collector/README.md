# pinshuo-collector

Reference collector for decision events (decision 0049; protocol `protocol/ingest/ingest.proto`). It pulls events from the Gateway's export service, writes them as per-day JSON Lines files, and remembers how far it has read.

## Usage

```sh
# Enable the export in gateway.toml first (turning it on counts as the user's consent to collection): export_listen = "unix:/run/pinshuo/export.sock"
pinshuo-collector --gateway unix:/run/pinshuo/export.sock --data-dir ~/.local/share/pinshuo/collector
```

Container: `podman build -f tools/pinshuo-collector/Containerfile -t pinshuo-collector:local .`, or `podman compose -f deploy/compose.yaml --profile collector up -d collector` (mounts the same `PINSHUO_RUN_DIR`; the data directory `PINSHUO_COLLECTOR_DIR` must be created first).

## Output

In the data directory:

- `events-YYYY-MM-DD.jsonl`: one event per line, split into files by the UTC date of the event time (0600). `type` is `pinyin`, `speech`, `correction` or `speech_miss` (decision 0053: `kind` is `no_speech`, `all_failed`, `cancelled` or `partial`, and `engines` lists `engine_id` with a `reason` of `no_speech`, `failed`, `empty` `pending` or `timeout`; decision 0054 adds `from_segments` on pinyin events, `hold_ms`/`wait_ms` on speech and speech_miss events, and `answered_ms` on lanes, each written only when set; decision 0056 adds `utterance_id` on speech and speech_miss events, naming the retained audio file `<yyyy-mm-dd>/<id>.opus` in the Gateway's audio store, written only when set); field names match `ingest.proto`; enums are written as lowercase names (e.g. `selection: "human_confirm"`, `kind: "rechosen"`). Every line has `boot_id` and `seq`; together they form the unique key.
- Break markers (in the same file): `type: "boot_changed"` (the Gateway restarted; events not yet pulled before the restart are lost) and `type: "gap"` (the buffer filled up and overwrote events not yet pulled; `missed` is the count).
- `cursor.json`: `{"boot_id", "after_seq"}`, written atomically.

## Semantics

- **At least once.** Events are written and flushed first, then the cursor. A crash between the two steps repeats the last batch after restart; downstream deduplicates by `(boot_id, seq)`.
- **Corrections do not change earlier lines.** The `target_seq` of a `correction` line points to an earlier decision with the same `boot_id`; downstream merges them itself.
- If the Gateway cannot be reached, it retries with backoff (starting at 1 second, up to 30 seconds); a corrupt cursor or an unwritable data directory makes it exit. Logs record only counts and status, never event content.

## Tests

`cargo test -p pinshuo-collector` (against an in-process fake export service).
