//! Retained speech audio commands (decision 0056): list, copy out, and clear the small Opus files the Gateway keeps when `speech_audio_retain_dir` is set.
//!
//! Like the vocabulary commands these work on files directly and need no running Gateway. The store is the directory the Gateway writes to; inside a container it is the mounted history directory,
//! so on the host it is `~/.local/share/pinshuo/history/audio` unless `--audio-dir` or `PINSHUO_AUDIO_DIR` says otherwise. Nothing here plays, decodes or sends audio anywhere.

use std::path::PathBuf;

use clap::{Args, Subcommand};
use pinshuo_config::audio_store::{self, AudioStore, Entry, Filter};
use serde_json::{json, Value};

use crate::{Ctx, Failure, Output};

#[derive(Args, Clone, Default)]
pub struct Select {
    /// Only this day, `yyyy-mm-dd` (UTC)
    #[arg(long, value_name = "DAY")]
    day: Option<String>,
    /// This day and later, `yyyy-mm-dd`
    #[arg(long, value_name = "DAY")]
    since: Option<String>,
    /// Earlier than this day, `yyyy-mm-dd`
    #[arg(long, value_name = "DAY")]
    before: Option<String>,
    /// Only this utterance id (the `utterance_id` of the decision events)
    #[arg(long, value_name = "ID")]
    id: Option<String>,
}

impl Select {
    fn is_empty(&self) -> bool {
        self.day.is_none() && self.since.is_none() && self.before.is_none() && self.id.is_none()
    }

    fn filter(&self) -> Result<Filter, Failure> {
        for (name, value) in [("--day", &self.day), ("--since", &self.since), ("--before", &self.before)] {
            if let Some(day) = value {
                if !audio_store::valid_day(day) {
                    return Err(Failure(format!("{name} must be a day like 2026-12-19, not {day:?}")));
                }
            }
        }
        Ok(Filter { day: self.day.clone(), since: self.since.clone(), before: self.before.clone(), id: self.id.clone() })
    }
}

#[derive(Subcommand)]
pub enum VoiceAudioCommand {
    /// List the retained utterances, oldest first, with their length and size (nothing is played; the audio stays in the store)
    List {
        #[command(flatten)]
        select: Select,
        /// Show at most this many, the newest ones; the summary still counts all that match
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
    },
    /// Copy the matching utterances to a directory (kept as `<day>/<id>.opus`, ready to hand to an analysis tool). The store itself is not changed
    Export {
        /// Destination directory; created if missing
        dest: PathBuf,
        #[command(flatten)]
        select: Select,
    },
    /// Delete retained audio (cannot be undone; requires --yes). Say which: a selection (`--before 2026-12-01`, `--id ...`) or `--all`
    Clear {
        #[command(flatten)]
        select: Select,
        /// Delete everything in the store
        #[arg(long)]
        all: bool,
        #[arg(long)]
        yes: bool,
    },
    /// Show the location of the store
    Path,
}

fn store(ctx: &Ctx) -> Result<AudioStore, Failure> {
    Ok(match &ctx.audio_dir {
        Some(dir) => AudioStore::new(dir),
        None => AudioStore::from_env()?,
    })
}

fn seconds(ms: Option<u64>) -> String {
    ms.map_or_else(|| "?".to_string(), |ms| format!("{}.{}s", ms / 1000, ms % 1000 / 100))
}

fn row(entry: &Entry) -> Value {
    json!({
        "id": entry.id,
        "day": entry.day,
        "bytes": entry.bytes,
        "duration_ms": entry.duration_ms,
        "modified_unix": entry.modified_unix,
        "path": entry.path.display().to_string(),
    })
}

fn summary(entries: &[Entry]) -> Value {
    let bytes: u64 = entries.iter().map(|e| e.bytes).sum();
    let duration_ms: u64 = entries.iter().filter_map(|e| e.duration_ms).sum();
    json!({"utterances": entries.len(), "bytes": bytes, "duration_ms": duration_ms})
}

fn kib(bytes: u64) -> String {
    format!("{:.1} KiB", bytes as f64 / 1024.0)
}

pub fn run(ctx: &Ctx, cmd: VoiceAudioCommand) -> Output {
    let store = store(ctx)?;
    match cmd {
        VoiceAudioCommand::Path => {
            let path = store.dir().display().to_string();
            Ok((json!({"path": path, "exists": store.dir().is_dir()}), path))
        }
        VoiceAudioCommand::List { select, limit } => {
            let entries = store.list(&select.filter()?)?;
            let shown = match limit {
                Some(n) if n < entries.len() => &entries[entries.len() - n..],
                _ => &entries[..],
            };
            let mut text: String = shown
                .iter()
                .map(|e| format!("{}\t{}\t{}\n", e.id, seconds(e.duration_ms), kib(e.bytes)))
                .collect();
            let total = summary(&entries);
            text.push_str(&format!(
                "{} retained, {} of speech, {}",
                entries.len(),
                seconds(Some(total["duration_ms"].as_u64().unwrap_or(0))),
                kib(total["bytes"].as_u64().unwrap_or(0))
            ));
            Ok((json!({"entries": shown.iter().map(row).collect::<Vec<_>>(), "summary": total}), text))
        }
        VoiceAudioCommand::Export { dest, select } => {
            let entries = store.list(&select.filter()?)?;
            let copied = store.copy_to(&entries, &dest)?;
            let total = summary(&entries);
            Ok((
                json!({"copied": copied, "dest": dest.display().to_string(), "summary": total}),
                format!("copied {copied} utterances ({}) to {}", kib(total["bytes"].as_u64().unwrap_or(0)), dest.display()),
            ))
        }
        VoiceAudioCommand::Clear { select, all, yes } => {
            if select.is_empty() && !all {
                return Err(Failure("say what to clear: a selection (--day, --since, --before, --id) or --all".into()));
            }
            if !select.is_empty() && all {
                return Err(Failure("use either a selection or --all, not both".into()));
            }
            let filter = select.filter()?;
            if !yes {
                let would = summary(&store.list(&filter)?);
                return Err(Failure(format!(
                    "clearing retained audio cannot be undone: this would delete {} utterances ({}); add --yes to confirm",
                    would["utterances"],
                    kib(would["bytes"].as_u64().unwrap_or(0))
                )));
            }
            let removed = store.clear(&filter)?;
            Ok((
                json!({"deleted": removed.files, "bytes": removed.bytes}),
                format!("deleted {} utterances ({})", removed.files, kib(removed.bytes)),
            ))
        }
    }
}
