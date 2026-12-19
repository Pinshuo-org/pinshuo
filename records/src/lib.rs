//! Pinshuo records center (reference implementation, decision 0050): reads the `events-*.jsonl` written by the collector, counts input and output per day,
//! and serves them to the statistics page through a read-only HTTP API.
//!
//! - The one exception is the utterances page (decision 0058): with `--audio-dir` it lists retained utterances with their text and plays the audio,.
//! - Read-only: does not write to the data directory and does not connect to the Gateway. The events are the user's input records; the API gives only counts, never text.
//! - Merged corrections: decisions undone by Backspace are not counted as output; re-chosen decisions (`rechosen`) count the new text.
//! - De-duplicated by `(boot_id, seq)`: the collector's at-least-once delivery replays the last batch after a crash.
//! - The day boundary comes from the UTC offset sent with the request (the browser's time zone); the UTC date in a file name is only used to split files.

pub mod api;
pub mod dataset;
pub mod model;
pub mod quality;
pub mod speech_report;
pub mod stats;
pub mod utterances;
pub mod vocab;

pub use api::{router, AppState};
