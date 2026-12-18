//! Pinshuo decision-event collector (decision 0049; protocol in `protocol/ingest/ingest.proto`).
//!
//! This is a reference implementation, deliberately kept minimal: it is a client of the Gateway export service, long-polls `Pull`, turns events into JSON as-is,
//! appends them by UTC date to `events-YYYY-MM-DD.jsonl`, then records "how far it has read" in `cursor.json`. Later data processing, pages
//! that read these files, or swapping in your own collector (the protocol is public), need no change to the Gateway.
//!
//! Semantics
//! - At least once: events are written and flushed first, then the cursor. If the process crashes between the two steps, it re-pulls the last batch after restart; downstream deduplicates by
//!   `(boot_id, seq)`.
//! - When the Gateway restarts (boot_id changes) or its buffer fills and overwrites events not yet pulled (a gap), a marker line is written to the file (`type` set to
//!   `boot_changed` or `gap`), so downstream knows there is a break instead of silently missing data.
//! - Logs record only counts and status, never event content.
//! - File permissions: directories 0700, files 0600.

mod addr;
mod json;
mod run;
mod store;

pub use addr::{parse_endpoint, Endpoint};
pub use json::event_to_json;
pub use run::{run, Config, Stop};
pub use store::{utc_date, Cursor, Store};
